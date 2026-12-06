//! VIC-II 6569R3 (PAL), cycle-stepped.
//!
//! Model (after Christian Bauer's VIC-II article): 63 cycles × 312 lines, cycles are
//! numbered 1..=63 like in the article. Each φ2 cycle is split into
//! [`Vic::phi1`] (raster/bad line logic, φ1 memory access, BA) before the CPU's bus
//! access and [`Vic::phi2`] (8 output pixels, c-access) after it.
//!
//! Output: a raw 504×312 framebuffer of 4-bit color indices covering the whole line
//! (63 cycles × 8 pixels) including blanking. Column 0 is the first pixel of cycle 1,
//! which is sprite X coordinate $194; X(c, i) below is pixel i of cycle c's columns.
//!
//! Timeline: relative to the CPU, the VIC logic runs 12 pixels behind those columns –
//! the CPU access in cycle c happens at X(c−1, 4). So cycle c renders its window
//! X(c−1, 4)..X(c, 3) (aligned to X ≡ 0 mod 8) after the CPU access; registers written
//! in cycle c act from the window's first pixel (mode bits, CSEL, border compare)
//! except: colors ($D020-$D02E) from its second pixel X(c−1, 5) (`colorsplit`,
//! lp-trigger/test1), XSCROLL from X(c, 4), the next window (border-bm-ysh2; one-window snapshot),
//! sprite X/MSB, priority, multicolor and X expansion from
//! X(c, 4) (spritex/testsuite, spritebug; one-window snapshot). Fetches, bad lines,
//! BA, raster IRQ and the vertical border compare stay bound to cycle numbers (φ1).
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
/// Raw framebuffer width (PAL): 63 cycles × 8 pixels.
pub const FB_WIDTH: usize = CYCLES_PER_LINE as usize * 8;
/// Raw framebuffer height (PAL): all raster lines.
pub const FB_HEIGHT: usize = LINES as usize;
/// Sprite X coordinate of framebuffer column 0 (first pixel of cycle 1, PAL).
pub const X_ORIGIN: u16 = 0x194;
/// The X coordinate counter wraps here (PAL: 504 positions).
pub const X_WRAP: u16 = 0x1F8;

/// Framebuffer column of sprite X coordinate `x` (0..$1F7) on the PAL 6569.
pub fn column_of_x(x: u16) -> usize {
    PAL.column_of_x(x)
}

/// Line geometry of a VIC revision: line length, frame height, the X coordinate of
/// every cycle's window and the cycle tables derived from them. Cycles 1..=54 are the
/// same on all revisions (Bauer); the NTSC chips insert their extra cycles before
/// sprite 0's p-access.
pub struct Timing {
    /// Cycles per line and lines per frame.
    pub cycles: u8,
    pub lines: u16,
    /// Framebuffer width (cycles × 8).
    pub fb_width: usize,
    /// The X counter wraps here (PAL $1F8, NTSC $200).
    pub x_wrap: u16,
    /// X coordinate of the first pixel of cycle c's window, X(c−1, 4) (index 1..=cycles).
    window_x: [u16; 66],
    /// Border edge pixels per window (see `BORDER_EDGES`).
    border_edges: [[(u8, u8); 66]; 2],
    sprite_ba: [u8; 66],
    sprite_slot: [u8; 66],
    /// Cycle in which MC is loaded and sprite display switches (PAL 58).
    pub sp_load: u8,
    /// First of the two sprite DMA check cycles (PAL 55; also the MxYE flip-flop
    /// toggle) – three cycles before sprite 0's p-access.
    pub sp_check: u8,
    /// System clock (φ2, Hz), mains frequency on the TOD pins (Hz) and the length of
    /// one C64 cycle in the common drive time base ([`crate::drive::C64_CYCLE_UNITS`]).
    pub clock_hz: u32,
    pub mains_hz: u32,
    pub cycle_units: u64,
    /// Visible crop: first X, first line, size (VICE's "normal" border crop).
    pub visible_x: u16,
    pub visible_y: usize,
    pub visible_w: usize,
    pub visible_h: usize,
}

impl Timing {
    /// `origin`: X of cycle 1's first pixel; `dup`: cycle whose window repeats the
    /// X coordinates of the previous one (0 = none; the 6567R8 has 520 pixels per line
    /// for 512 X values).
    const fn new(cycles: u8, lines: u16, origin: u16, wrap: u16, dup: usize, sp0: u8) -> Timing {
        let n = cycles as usize;
        let mut window_x = [0u16; 66];
        let mut c = 1;
        let mut x = (origin + wrap - 4) % wrap;
        while c <= n {
            if c > 1 && c != dup {
                x = (x + 8) % wrap;
            }
            window_x[c] = x;
            c += 1;
        }
        let mut border_edges = [[(8u8, 8u8); 66]; 2];
        let mut c = 1;
        while c <= n {
            border_edges[0][c] = (
                Self::at(window_x[c], wrap, 31),
                Self::at(window_x[c], wrap, 335),
            );
            border_edges[1][c] = (
                Self::at(window_x[c], wrap, 24),
                Self::at(window_x[c], wrap, 344),
            );
            c += 1;
        }
        // Sprite n's p-access: from `sp0` on, every second cycle, wrapping into the
        // next line.
        let mut p_cycle = [0u8; 8];
        let mut i = 0;
        while i < 8 {
            p_cycle[i] = ((sp0 as usize - 1 + 2 * i) % n + 1) as u8;
            i += 1;
        }
        let mut sprite_ba = [0u8; 66];
        let mut sprite_slot = [NO_SPRITE; 66];
        let mut i = 0;
        while i < 8 {
            let p = p_cycle[i] as usize;
            // BA goes low three cycles before the p-access and stays low through the
            // two access cycles.
            let mut k = 0;
            while k < 5 {
                let c = (p + n - 3 + k - 1) % n + 1;
                sprite_ba[c] |= 1 << i;
                k += 1;
            }
            sprite_slot[p] = i as u8;
            sprite_slot[p % n + 1] = i as u8 | 8;
            i += 1;
        }
        Timing {
            cycles,
            lines,
            fb_width: n * 8,
            x_wrap: wrap,
            window_x,
            border_edges,
            sprite_ba,
            sprite_slot,
            sp_load: 58,
            sp_check: sp0 - 3,
            clock_hz: 985_248,
            mains_hz: 50,
            cycle_units: crate::drive::C64_CYCLE_UNITS,
            visible_x: 0x1F0,
            visible_y: 16,
            visible_w: 384,
            visible_h: 272,
        }
    }

    const fn ntsc_clock(mut self) -> Timing {
        self.clock_hz = 1_022_727;
        self.mains_hz = 60;
        self.cycle_units = crate::drive::NTSC_C64_CYCLE_UNITS;
        self
    }

    const fn at(x0: u16, wrap: u16, x: u16) -> u8 {
        let off = (x + wrap - x0) % wrap;
        if off < 8 { off as u8 } else { 8 }
    }

    const fn crop(mut self, x: u16, y: usize, w: usize, h: usize) -> Timing {
        self.visible_x = x;
        self.visible_y = y;
        self.visible_w = w;
        self.visible_h = h;
        self
    }

    /// X coordinate of pixel `i` (0..8) of cycle `c`'s columns, X(c, i).
    #[inline]
    pub fn x_at(&self, c: u8, i: u16) -> u16 {
        (self.window_x[c as usize] + 4 + i) % self.x_wrap
    }

    /// X coordinate of framebuffer column `col`.
    pub fn x_of_col(&self, col: usize) -> u16 {
        let col = col % self.fb_width;
        // Cycle c draws columns (c−1)·8−4 ..= (c−1)·8+3; columns past the line's last
        // window belong to cycle 1 of the next line.
        let c = ((col + 4) / 8 + 1).min(self.cycles as usize + 1);
        let (c, k) = if c > self.cycles as usize {
            (1, col + 4 - self.fb_width)
        } else {
            (c, (col + 4) % 8)
        };
        (self.window_x[c] + k as u16) % self.x_wrap
    }

    /// Framebuffer column of X coordinate `x` (the first one if it repeats).
    pub fn column_of_x(&self, x: u16) -> usize {
        (0..self.fb_width)
            .find(|&col| self.x_of_col(col) == x)
            .unwrap_or(0)
    }

    /// Framebuffer length in bytes.
    pub fn fb_len(&self) -> usize {
        self.fb_width * self.lines as usize
    }
}

/// PAL 6569/8565: 63 × 312, cycle 1 starts at X = $194, 504 X positions.
pub static PAL: Timing = Timing::new(63, 312, 0x194, 0x1F8, 0, 58);
/// NTSC 6567R8/8562: 65 × 263, cycle 1 at X = $19C (Bauer); 520 pixels for 512 X
/// values: one window repeats its predecessor's X range (which one: verify).
/// Sprite 0's p-access in cycle 59, sprites 4-7 in 2, 4, 6, 8 (phi1timing_ntsc,
/// real 6567R8/8562 measurement – Bauer's diagram has them one cycle later).
pub static NTSC: Timing = Timing::new(65, 263, 0x19C, 0x200, 64, 59)
    .crop(0x1F8, 28, 384, 247)
    .ntsc_clock();
/// NTSC 6567R56A: 64 × 262, cycle 1 at X = $19C like the R8 (spritex/testsuite_ntscold
/// fails for every other origin), 512 pixels for 512 X values (no repeated window).
/// Sprite 0's p-access in cycle 59 like the R8 (phi1timing_ntscold, spritesteal_ntscold).
pub static NTSC_OLD: Timing = Timing::new(64, 262, 0x19C, 0x200, 0, 59)
    .crop(0x1F8, 28, 384, 247)
    .ntsc_clock();

const _: () = assert!(PAL.border_edges[0][55].1 == 7 && PAL.border_edges[1][57].1 == 0);
const _: () =
    assert!(PAL.window_x[1] & 7 == 0 && NTSC.window_x[1] & 7 == 0 && NTSC_OLD.window_x[1] & 7 == 0);

/// Light pen X latch: offset from the first pixel of the trigger cycle (verify).
const LP_X_OFFSET: u16 = 8;
/// The 8565 latches 2 pixels (one X/2 step) earlier (lp-trigger/test2new: X/2 = 1
/// where the 6569 gives 2).
const LP_X_OFFSET_8565: u16 = 6;

/// Cycles a light pen device keeps the LP input low after the cycle in which the beam
/// passed its pixel: a short photodiode pulse.
pub const PEN_PULSE: u8 = 2;

/// Light pen X latched when the input is already low at the re-arm in line 0 (from the
/// split-tests/lightpen 6569 dump; the mechanism behind the odd value is unknown).
const LP_REARM_X: u16 = 0x1A2;

/// Pixel of the write window from which $D01B-$D01D act: X(c, 2), two pixels before
/// sprite X/MSB (ss-pri*, spritebug-104/105/106).
const SP_MODE_PIXEL: u32 = 6;

/// [`Vic::gmode`]: a mode switch still in progress at the start of this window.
const GMODE_CARRY: u8 = 0x80;
/// [`Vic::gmode`] with [`GMODE_CARRY`]: MCM was cleared after a multicolor character.
const GMODE_WAS_MC: u8 = 0x40;

/// Pixels (of the write window; 8 and up reach into the next one) from which a mode bit
/// write acts, per chip family. Rising and falling bits differ, and the analog delays
/// differ between NMOS and HMOS chips (videomode readme: also per chip and temperature).
struct ModeTiming {
    /// ECM set / cleared.
    ecm: (usize, usize),
    /// BMM set / cleared / cleared while ECM stays set (colors and pixel data).
    bmm: (usize, usize, usize),
    /// BMM cleared: end of the invalid modes' black.
    bmm_black_off: usize,
    /// MCM set / cleared: start and end of the invalid modes' black.
    mcm_black: (usize, usize),
    /// MCM cleared out of an invalid mode: last pixel that can repeat the one before.
    hold_invalid: usize,
    /// The last black pixel of an ECM/BMM switch out of an invalid mode (pixel 8)
    /// already shows the new mode when the shifter loads there and the pixel is
    /// foreground.
    fg_early: bool,
}

/// NMOS 6569/6567: real breadbin references of videomode, modesplit and fetchsplit.
const MODE_NMOS: ModeTiming = ModeTiming {
    ecm: (4, 6),
    bmm: (4, 6, 5),
    bmm_black_off: 5,
    mcm_black: (4, 5),
    hold_invalid: 7,
    fg_early: false,
};

/// HMOS 8565/8562: modesplit `-8565` (matched against a C64C) – ECM/BMM act 2-4 pixels
/// later than on the 6569, MCM the same; `fg_early` and the MCM-fall rules come from the
/// videomode `-8565` C64C references (verify).
const MODE_HMOS: ModeTiming = ModeTiming {
    ecm: (8, 9),
    bmm: (8, 8, 9),
    bmm_black_off: 9,
    mcm_black: (4, 4),
    hold_invalid: 6,
    fg_early: true,
};

/// Byte i = bit i of the index.
const SPREAD: [u64; 256] = {
    let mut t = [0u64; 256];
    let mut x = 0;
    while x < 256 {
        let mut i = 0;
        while i < 8 {
            t[x] |= (((x >> i) & 1) as u64) << (8 * i);
            i += 1;
        }
        x += 1;
    }
    t
};

/// Byte i = bit 7 − i of the index (8 sprite pixels, MSB first).
const SPREAD_REV: [u64; 256] = {
    let mut t = [0u64; 256];
    let mut x = 0;
    while x < 256 {
        let mut i = 0;
        while i < 8 {
            t[x] |= (((x >> (7 - i)) & 1) as u64) << (8 * i);
            i += 1;
        }
        x += 1;
    }
    t
};

/// Never matches a [`Vic::cycle_stamp`].
const NO_STAMP: u32 = u32::MAX;

/// Placeholder colors (16 + register index) used while a color write is half visible
/// in a window; replaced per pixel afterwards (see [`Vic::resolve_colors`]).
const COLOR_CODES: [u8; 16] = {
    let mut t = [0u8; 16];
    let mut i = 0;
    while i < 16 {
        t[i] = 16 + i as u8;
        i += 1;
    }
    t
};

/// Per cycle: sprite number | phase << 3 (phase 0 = p-access cycle, 1 = the cycle
/// after), or `NO_SPRITE` (`Timing::sprite_slot`).
const NO_SPRITE: u8 = 0xFF;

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
    /// ROM the VIC sees instead of RAM: the character ROM at $1000-$1FFF of banks
    /// 0 and 2, or in Ultimax mode the upper 4K of the cartridge's ROMH at
    /// $3000-$3FFF of every bank.
    pub chargen: &'a [u8; 0x1000],
    /// Address bits 12-13 that select `chargen` ($1000, Ultimax $3000).
    pub rom_sel: u16,
    /// Bank bits that must be clear for `chargen` to show ($4000, Ultimax 0).
    pub rom_banks: u16,
    pub color: &'a [u8; 0x400],
    /// Bank base ($0000, $4000, $8000, $C000).
    pub bank: u16,
    /// CPU data bus value of this cycle (seen in c-accesses while AEC is still high).
    pub cpu_data: u8,
    /// `Some(v)`: nothing drives the bus where `chargen` would show; reads float to
    /// `v` (Retro Replay Ultimax mode in φ2).
    pub open: Option<u8>,
}

impl VicMem<'_> {
    #[inline]
    pub fn read(&self, addr: u16) -> u8 {
        let a = addr & 0x3FFF;
        if a & 0x3000 == self.rom_sel && self.bank & self.rom_banks == 0 {
            match self.open {
                Some(v) => v,
                None => self.chargen[(a & 0x0FFF) as usize],
            }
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

/// Color registers written in the current cycle: set by the CPU access, cleared by
/// the same cycle's window, so it is never saved (always 0 between ticks).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ColWritten(u16);

impl crate::state::Field for ColWritten {
    fn field(&mut self, _s: &mut crate::state::Snap) {
        self.0 = 0;
    }
}

/// VIC-II revision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VicModel {
    /// 6569 (R3/R5): PAL breadbin and early C64C boards, NMOS.
    #[default]
    Mos6569,
    /// 8565 (HMOS-II): later PAL C64C boards.
    Mos8565,
    /// 6567R8: NTSC breadbin, 65 cycles × 263 lines.
    Mos6567R8,
    /// 6567R56A: early NTSC breadbin, 64 cycles × 262 lines.
    Mos6567R56A,
    /// 8562 (HMOS-II): NTSC C64C – 6567R8 timing with the 8565's grey dot and light pen.
    Mos8562,
    /// Early 8565 (VICE `8565early` references): no grey dot – the first pixel of a
    /// color write window already shows the new color (6569: the old one).
    Mos8565Early,
}

impl VicModel {
    pub fn name(self) -> &'static str {
        match self {
            VicModel::Mos6569 => "6569",
            VicModel::Mos8565 => "8565",
            VicModel::Mos6567R8 => "6567R8",
            VicModel::Mos6567R56A => "6567R56A",
            VicModel::Mos8562 => "8562",
            VicModel::Mos8565Early => "8565early",
        }
    }

    /// Line geometry of this revision.
    pub fn timing(self) -> &'static Timing {
        match self {
            VicModel::Mos6569 | VicModel::Mos8565 | VicModel::Mos8565Early => &PAL,
            VicModel::Mos6567R8 | VicModel::Mos8562 => &NTSC,
            VicModel::Mos6567R56A => &NTSC_OLD,
        }
    }

    /// HMOS-II chip (8565, 8562, early 8565): light pen one X/2 unit earlier.
    pub fn is_hmos(self) -> bool {
        matches!(
            self,
            VicModel::Mos8565 | VicModel::Mos8562 | VicModel::Mos8565Early
        )
    }

    /// Light grey on the first pixel of every color register write (8565, 8562).
    pub fn grey_dot(self) -> bool {
        matches!(self, VicModel::Mos8565 | VicModel::Mos8562)
    }

    /// NTSC chip (1.0227 MHz system clock, 60 Hz mains).
    pub fn is_ntsc(self) -> bool {
        self.timing().lines != PAL.lines
    }

    /// Chip or machine preset name (`c64`, `c64c`, `ntsc`, `ntsc-old`, `c64c-ntsc`;
    /// case-insensitive).
    pub fn by_name(s: &str) -> Option<VicModel> {
        match s.to_ascii_lowercase().as_str() {
            "6569" | "old" | "c64" | "pal" => Some(VicModel::Mos6569),
            "8565" | "new" | "c64c" => Some(VicModel::Mos8565),
            "6567r8" | "6567" | "ntsc" | "c64-ntsc" => Some(VicModel::Mos6567R8),
            "6567r56a" | "r56a" | "ntscold" | "ntsc-old" | "c64-ntsc-old" => {
                Some(VicModel::Mos6567R56A)
            }
            "8562" | "ntscnew" | "c64c-ntsc" => Some(VicModel::Mos8562),
            "8565early" | "c64c-early" => Some(VicModel::Mos8565Early),
            _ => None,
        }
    }

    /// All revisions in declaration order (= savestate tag; later additions last).
    pub const ALL: [VicModel; 6] = [
        VicModel::Mos6569,
        VicModel::Mos8565,
        VicModel::Mos6567R8,
        VicModel::Mos6567R56A,
        VicModel::Mos8562,
        VicModel::Mos8565Early,
    ];

    /// Machine preset built around this chip (#141: a preset sets the VIC, the system
    /// clock and the mains frequency; SID and CIA stay separate options).
    pub fn preset(self) -> &'static str {
        match self {
            VicModel::Mos6569 => "c64",
            VicModel::Mos8565 => "c64c",
            VicModel::Mos6567R8 => "ntsc",
            VicModel::Mos6567R56A => "ntsc-old",
            VicModel::Mos8562 => "c64c-ntsc",
            VicModel::Mos8565Early => "c64c-early",
        }
    }

    /// Human-readable preset name.
    pub fn preset_label(self) -> &'static str {
        match self {
            VicModel::Mos6569 => "C64 PAL (6569)",
            VicModel::Mos8565 => "C64C PAL (8565)",
            VicModel::Mos6567R8 => "C64 NTSC (6567R8)",
            VicModel::Mos6567R56A => "C64 NTSC old (6567R56A)",
            VicModel::Mos8562 => "C64C NTSC (8562)",
            VicModel::Mos8565Early => "C64C PAL early (8565, no grey dot)",
        }
    }
}

/// Loop state of one sprite's window in [`Vic::draw_sprites`].
#[derive(Clone, Copy)]
struct SpRun {
    b: u8,
    xff: bool,
    shifting: bool,
    armed: bool,
    vals: u64,
}

/// Sprite multicolor pair state where it differs from the canonical one (pair phase
/// aligned to the sprite start, latch = aligned pair of the current bit). Only a
/// mid-sprite MxMC switch leaves it: spritesplit `ss-hires-mc*`/`ss-mc-hires*`
/// references of the 6569 and the 8565 (SPEC "Sprite multicolor split"). Sprites in
/// `odd` take the per-pixel path in [`Vic::draw_sprites`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SpPairs {
    /// Sprites whose pair state is not canonical.
    odd: u8,
    /// Pair flip-flop (bit n set: sprite n shows the second half of a pair).
    ff: u8,
    /// MC→hires switch waiting for the next shift clock (still shown as multicolor).
    hpend: u8,
    /// Latched pair per sprite.
    latch: [u8; 8],
}

impl crate::state::Field for SpPairs {
    fn field(&mut self, s: &mut crate::state::Snap) {
        // Formats before 5 have no pair state: canonical.
        if s.loading() && s.format() < 5 {
            *self = SpPairs::default();
            return;
        }
        let SpPairs {
            odd,
            ff,
            hpend,
            latch,
        } = self;
        odd.field(s);
        ff.field(s);
        hpend.field(s);
        latch.field(s);
    }
}

impl crate::state::Field for VicModel {
    fn field(&mut self, s: &mut crate::state::Snap) {
        // Format 2 states have no model: they come from a 6569.
        if s.loading() && s.format() < 3 {
            *self = VicModel::Mos6569;
            return;
        }
        // Tags follow the declaration order (format 4: NTSC chips may appear).
        let t = s.tag(*self as u8, VicModel::ALL.len() as u8);
        if s.loading() {
            *self = VicModel::ALL[t as usize];
        }
    }
}

#[derive(Clone)]
pub struct Vic {
    /// Chip revision (the VIC has no reset: switching it keeps the raster running).
    /// Change it with [`Vic::set_model`] (the line geometry follows it).
    pub model: VicModel,
    /// Line geometry of `model`.
    t: &'static Timing,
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
    /// Sprites whose display was switched on in this line's cycle 58 (armed with the
    /// bus data their s-access cycles saw without DMA, sbsprf24-164).
    sp_new: u8,
    /// Sprites whose display was switched off in this line's cycle 58 (DMA ended in
    /// cycle 16): armed data still starts before X(58, 0), then it is dropped.
    sp_gone: u8,
    sp_shifting: u8,
    /// Sprite X coordinates (with MSB), priority, multicolor and X expansion as seen by
    /// the sprite sequencers: one window behind the registers (spritex/testsuite: a
    /// write in cycle c acts from X(c, 4)).
    sp_x: [u16; 8],
    sp_pri: u8,
    sp_mcm: u8,
    sp_xexp: u8,
    sp_reg_pend: bool,
    pub sp_mcbase: [u8; 8],
    pub sp_mc: [u8; 8],
    /// s-access data (24 bits, first byte in bits 16-23).
    sp_data: [u32; 8],
    /// Shift register contents, bits shifted out since the X match and the X
    /// expansion flip-flops (bit n set: sprite n repeats the current bit once more).
    sp_shift: [u32; 8],
    sp_pos: [u8; 8],
    sp_xff: u8,
    /// Multicolor pair state after a mid-sprite MxMC switch (see [`SpPairs`]).
    sp_pairs: SpPairs,
    /// Collision registers $D01E (sprite-sprite) and $D01F (sprite-background).
    pub coll_ss: u8,
    pub coll_sb: u8,
    /// Cycle stamps of the last read of $D01E / $D01F and of the cycle after it: a
    /// read also clears the collisions of the next 12 pixels, the window drawn in the
    /// read cycle and the first half of the next one (spritevssprite, real-HW table).
    coll_clr: [(u32, u32); 2],

    // Graphics sequencer.
    /// g-access data of this cycle (armed at the end of this cycle's window).
    gfetch: GData,
    /// Data armed for loading into the shift register at X & 7 == XSCROLL.
    glatch: GData,
    shifter: u8,
    /// c-data belonging to the bits in the shift register.
    shift_c: u16,
    mc_phase: bool,
    mc_pair: u8,
    /// Mode bits (ECM BMM MCM) the sequencer ended the last window with: a mode
    /// write acts a few pixels into its window ([`Self::draw_gfx_split`]). On the HMOS
    /// chips a switch can reach into the next window: then [`GMODE_CARRY`] is set and
    /// the byte holds the old mode (bits 0-2), the new one (3-5) and [`GMODE_WAS_MC`].
    gmode: u8,
    /// $D011 as seen in the previous cycle's φ1.
    g_ctrl: u8,

    main_border: bool,
    vert_border: bool,
    /// Vertical flip-flop as taken over at the left edge: blanks the sequencer output
    /// to the background color for the line (visible where the main border is open);
    /// c-data is not reloaded meanwhile, so the color of the last loaded c-data stays
    /// (border-bm-idle vs border-bm-ysh).
    gfx_blank: bool,

    /// Colors ($D020-$D02E, masked) as seen by pixel 0 (`col_a`) and pixels 1-7
    /// (`col_b`) of the current window, `col_split` = a color was written this cycle.
    /// XSCROLL as seen by the sequencer; `xs_pend` = written this cycle, taken over at
    /// the window end.
    col_a: [u8; 16],
    col_b: [u8; 16],
    xscroll: u8,
    xs_pend: bool,
    col_split: bool,
    /// Color registers written in this cycle (8565 grey dot; always 0 between ticks).
    col_written: ColWritten,

    /// Light pen: input level (`true` = low), triggered this frame, latched X/2 and Y.
    lp_low: bool,
    lp_triggered: bool,
    pub lpx: u8,
    pub lpy: u8,
    /// Light pen device (see [`Self::set_pen`]): cycle (0 = no pen) and line whose
    /// window draws the pen's pixel, its column and line, brightness gate, and the
    /// remaining cycles it keeps the LP input low after a hit.
    pen_cycle: u8,
    pen_draw_line: u16,
    pen_col: u16,
    pen_line: u16,
    pen_min_luma: u8,
    /// Latch offset of the pen/gun kind (pixels, lines; x64sc black box, M6d S2).
    pen_off: (i16, i16),
    pen_hold: u8,

    /// Deferred windows (line batching, backlog #139): windows without sprites, with
    /// no register write in their cycle and no light pen device, are only recorded –
    /// cycles `pend_from..=pend_to` of `pend_line` (`pend_from` 0 = none) with the
    /// g-data each cycle armed – and rendered in one pass by [`Self::flush`] before
    /// anything that could change their output: a register write, a change of the
    /// vertical border flip-flop, the next window drawn directly.
    pend_from: u8,
    pend_to: u8,
    pend_line: u16,
    pend_g: [GData; 66],
    /// A register was written in this cycle: its window is drawn directly.
    dirty: bool,
    /// Draw every window directly (equivalence tests).
    pub no_defer: bool,

    /// Value read in the last φ1 access (seen by the CPU as open bus).
    pub phi1_data: u8,
    /// Frames completed (incremented when line 0 starts).
    pub frame: u64,
    /// Raw framebuffer being drawn.
    /// `timing().fb_width` × `timing().lines`.
    pub fb: Box<[u8]>,
    /// Last completed frame.
    pub last_frame: Box<[u8]>,
    /// Layer map (#133), only while asked for ([`Vic::set_layers`]): which layer
    /// each pixel of the frame comes from. Not part of savestates.
    layers: Option<Box<LayerMaps>>,
}

/// Layer of a pixel in [`Vic::last_layers`] (#133).
pub mod layer {
    /// Background colour ($D021, or the background bits of multicolor/ECM graphics).
    pub const BACKGROUND: u8 = 0;
    /// Foreground graphics: character or bitmap pixels that sprites with priority
    /// go behind (the bits that count for sprite-background collisions).
    pub const FOREGROUND: u8 = 1;
    /// Border.
    pub const BORDER: u8 = 2;
    /// Sprite n (the visible one, after priorities) = `SPRITE + n`.
    pub const SPRITE: u8 = 8;
}

/// Layer maps of the frame being drawn and the last completed one.
#[derive(Clone)]
struct LayerMaps {
    cur: Box<[u8]>,
    last: Box<[u8]>,
    /// Sprite pixels drawn in the current window (byte masks as in `draw_sprites`)
    /// and the sprites with a pixel there (bit n of byte i).
    sp_draw: u64,
    sp_hits: u64,
}

impl Default for Vic {
    fn default() -> Self {
        Self::new()
    }
}

impl Vic {
    pub fn new() -> Self {
        Vic {
            model: VicModel::Mos6569,
            t: &PAL,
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
            sp_new: 0,
            sp_gone: 0,
            sp_shifting: 0,
            sp_x: [0; 8],
            sp_pri: 0,
            sp_mcm: 0,
            sp_xexp: 0,
            sp_reg_pend: false,
            sp_mcbase: [0; 8],
            sp_mc: [0; 8],
            sp_data: [0; 8],
            sp_shift: [0; 8],
            sp_pos: [0; 8],
            sp_xff: 0,
            sp_pairs: SpPairs::default(),
            coll_ss: 0,
            coll_sb: 0,
            coll_clr: [(NO_STAMP, NO_STAMP); 2],
            gfetch: GData::NONE,
            glatch: GData::NONE,
            shifter: 0,
            shift_c: 0,
            mc_phase: false,
            mc_pair: 0,
            gmode: 0,
            g_ctrl: 0,
            main_border: true,
            vert_border: true,
            gfx_blank: true,
            col_a: [0; 16],
            col_b: [0; 16],
            xscroll: 0,
            xs_pend: false,
            col_split: false,
            col_written: ColWritten(0),
            lp_low: false,
            lp_triggered: false,
            lpx: 0,
            lpy: 0,
            pen_cycle: 0,
            pen_draw_line: 0,
            pen_col: 0,
            pen_line: 0,
            pen_min_luma: 0,
            pen_off: (0, 0),
            pen_hold: 0,
            pend_from: 0,
            pend_to: 0,
            pend_line: 0,
            pend_g: [GData::NONE; 66],
            dirty: false,
            no_defer: false,
            phi1_data: 0xFF,
            frame: 0,
            fb: vec![0; PAL.fb_len()].into_boxed_slice(),
            last_frame: vec![0; PAL.fb_len()].into_boxed_slice(),
            layers: None,
        }
    }

    /// Line geometry of the current model.
    #[inline]
    pub fn timing(&self) -> &'static Timing {
        self.t
    }

    /// Switch the revision. A change of line geometry (PAL ↔ NTSC) reallocates the
    /// framebuffers and restarts the frame at line 0, cycle 1.
    pub fn set_model(&mut self, model: VicModel) {
        self.flush();
        self.model = model;
        let t = model.timing();
        if !std::ptr::eq(t, self.t) {
            self.t = t;
            self.fb = vec![0; t.fb_len()].into_boxed_slice();
            self.last_frame = vec![0; t.fb_len()].into_boxed_slice();
            if self.layers.is_some() {
                self.set_layers(true);
            }
            self.line = 0;
            self.cycle = 1;
            self.raster_y = 0;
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
            0x1E => {
                self.coll_ss = 0;
                self.coll_clr[0] = self.clear_stamps();
            }
            0x1F => {
                self.coll_sb = 0;
                self.coll_clr[1] = self.clear_stamps();
            }
            _ => {}
        }
        v
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        self.flush();
        self.dirty = true;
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
                if self.cycle == self.t.sp_check {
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
            0x00..=0x10 | 0x1B..=0x1D if r & 1 == 0 || r >= 0x10 => {
                self.regs[r] = value;
                self.sp_reg_pend = true;
            }
            0x16 => {
                self.regs[r] = value;
                self.xs_pend = true;
            }
            0x20..=0x2E => {
                self.regs[r] = value;
                self.col_b[r - 0x20] = value & 0x0F;
                if self.model.grey_dot() {
                    // Every write shows the grey dot, also one that keeps the value.
                    self.col_written.0 |= 1 << (r - 0x20);
                    self.col_split = true;
                } else {
                    self.col_split = self.col_a != self.col_b;
                }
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
            if self.line != 0 {
                self.raster_y = self.line;
            }
            // The light pen latch is blocked from here to its re-arm in line 0
            // (split-tests/lightpen, see `set_lightpen`).
            if self.line == self.t.lines - 1 {
                self.lp_triggered = true;
            }
        } else if c == 2 && self.line == 0 {
            self.raster_y = 0;
            self.vcbase = 0;
            self.den_latch = false;
            self.refresh = 0xFF;
        }

        // The vertical border flip-flop follows RSEL/DEN every cycle.
        self.vertical_border_check();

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
        // A bad line ends idle state at once (c-accesses, RC), but the g-access of this
        // cycle still runs in idle state: display logic sees it one cycle later
        // (colorfetchbug: late bad line after cycle 14).
        let g_display = self.display_state;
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
            c if c == self.t.sp_check => {
                self.sp_exp ^= self.regs[0x17];
                self.sprite_dma_check();
            }
            c if c == self.t.sp_check + 1 => self.sprite_dma_check(),
            c if c == self.t.sp_load => {
                let ymatch = self.sprite_y_match();
                self.sp_mc = self.sp_mcbase;
                // A sprite switched on here starts at an X match later in this line
                // with whatever its data buffer holds (sbsprf24-164: sprite 6 at $164
                // shows the bus data of its own s-access cycles 7/8).
                self.sp_new = self.sp_dma & ymatch & self.regs[0x15] & !self.sp_display;
                // Display ends here, not with the DMA in cycle 16: sprites 3-5 in
                // sbsprf24 still show their last row after cycle 16, sprite 6 at $164
                // (same fetch cycles, X match after cycle 58) does not.
                self.sp_gone = self.sp_display & !self.sp_dma;
                self.sp_display = (self.sp_display & !self.sp_gone) | self.sp_new;
                self.sp_armed |= self.sp_new;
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
            16..=55 => self.g_access(mem, g_display),
            _ => match self.t.sprite_slot[c as usize] {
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
                        // Without DMA the data buffer still latches the idle access.
                        let v = mem.read(0x3FFF);
                        self.sp_data[n] = (self.sp_data[n] & !0xFF00) | (v as u32) << 8;
                        v
                    }
                }
            },
        };
        self.g_ctrl = self.ctrl1();

        self.ba_low = (self.bad_line && (12..=54).contains(&c))
            || self.sp_dma & self.t.sprite_ba[c as usize] != 0;
        self.ba_cycles = if self.ba_low {
            self.ba_cycles.saturating_add(1)
        } else {
            0
        };
    }

    /// Second half of the cycle (after the CPU's access): 8 pixels, c-access or s-access.
    pub fn phi2(&mut self, mem: &VicMem) {
        let c = self.cycle;
        if c == 1 && self.line == 0 {
            self.lightpen_rearm();
        }
        let slot = self.t.sprite_slot[c as usize];
        let n = (slot & 7) as usize;
        let dma = slot != NO_SPRITE && self.sp_dma & (1 << n) != 0;
        // Without DMA the CPU has the bus in φ2 and the sprite's data buffer latches its
        // data bus instead (sbsprf24: first and third byte), at the same points.
        let idle = slot != NO_SPRITE && !dma;
        if idle && slot & 8 != 0 {
            self.sp_data[n] = (self.sp_data[n] & !0xFF) | mem.cpu_data as u32;
        }
        if dma && slot & 8 != 0 {
            // The third byte completes the line's data: the sprite can start at an X
            // match from the window's last pixel on (spritex test 16: X = 367 for
            // sprite 0), see [`Self::sprite_starts`].
            self.s_access(mem, n, 0);
            self.sp_armed |= self.sp_display & (1 << n);
        }
        if c != 1
            && !self.dirty
            && self.sp_armed | self.sp_shifting == 0
            && c != self.pen_cycle
            && !self.no_defer
            && self.layers.is_none()
        {
            if self.pend_from == 0 {
                self.pend_from = c;
                self.pend_line = self.line;
            }
            self.pend_to = c;
            self.pend_g[c as usize] = std::mem::replace(&mut self.gfetch, GData::NONE);
        } else {
            self.draw();
        }
        if c == self.pen_cycle && self.line == self.pen_draw_line {
            self.pen_sense();
        }
        if dma && slot & 8 == 0 {
            self.s_access(mem, n, 16);
        } else if idle && slot & 8 == 0 {
            self.sp_data[n] = (self.sp_data[n] & !0xFF_0000) | (mem.cpu_data as u32) << 16;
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
        if self.cycle > self.t.cycles {
            self.cycle = 1;
            self.line += 1;
            if self.line == self.t.lines {
                self.line = 0;
            }
        }
    }

    fn g_access(&mut self, mem: &VicMem, display: bool) -> u8 {
        // $D011 for the address and its value one cycle earlier. The 8565 sees a mode
        // write one cycle later than the 6569 and switches the address cleanly, without
        // the intermediate addresses of a falling ECM/BMM (modesplit/videomode `-8565`,
        // C64C references).
        let (ctrl1, prev) = if self.model.is_hmos() {
            (self.g_ctrl, self.g_ctrl)
        } else {
            (self.ctrl1(), self.g_ctrl)
        };
        let ecm = ctrl1 & 0x40 != 0;
        let bmm = ctrl1 & 0x20 != 0;
        // BMM cleared by the previous cycle's write.
        let bmm_fell = prev & !ctrl1 & 0x20 != 0;
        let (data, c) = if display {
            let c = self.vmatrix[self.vmli as usize];
            let bm_addr =
                (((self.regs[0x18] & 0x08) as u16) << 10) | (self.vc << 3) | self.rc as u16;
            let ch_addr =
                (((self.regs[0x18] & 0x0E) as u16) << 10) | ((c & 0xFF) << 3) | self.rc as u16;
            let mut addr = if bmm { bm_addr } else { ch_addr };
            if bmm_fell {
                // BMM cleared by the previous cycle's write: the address lines switch to
                // the character address at different speeds – bits 8, 9, 12 and 13
                // already have, bits 3-7, 10 and 11 still come from the bitmap address
                // (fitted to 18 cases in videomode2/-v/-x/-y and vicii_reg_timing, all
                // real-6569 references; verify).
                // With ECM set bit 11 has switched too (modesplit, 25 cases; verify).
                addr = if ecm {
                    (ch_addr & 0x3B07) | (bm_addr & 0x04F8)
                } else {
                    (ch_addr & 0x3307) | (bm_addr & 0x0CF8)
                };
            }
            let ecm_fell = prev & !ctrl1 & 0x40 != 0;
            if ecm {
                addr &= 0x39FF;
            } else if ecm_fell && prev & 0x20 == 0 {
                // ECM cleared by the previous cycle's write while the address was a
                // character address: the character pointer stays masked one more
                // g-access (modesplit, real-6569 breadbin reference; the "unsafe"
                // vicii_reg_timing reference disagrees, videomode-z has the bitmap case
                // without it).
                addr &= 0x39FF;
            }
            self.vc = (self.vc + 1) & 0x3FF;
            self.vmli = (self.vmli + 1) & 0x3F;
            (mem.read(addr), c)
        } else {
            // A bad line that starts in this cycle (DMA delay out of idle state): the
            // idle fetch reads $38FF instead of $3FFF on the 6569 (vsp-tester, real
            // hardware; VICE bug 1855 – the 8565 reads $3807).
            let a = if self.bad_line { 0x38FF } else { 0x3FFF };
            (mem.read(if ecm { a & 0x39FF } else { a }), 0)
        };
        self.gfetch = GData::new(data, c);
        data
    }

    /// One s-access of sprite `n`: the byte goes to bits `shift..shift+8` of its data.
    #[inline]
    fn s_access(&mut self, mem: &VicMem, n: usize, shift: u32) -> u8 {
        let addr = (self.sprite_ptr[n] as u16) << 6 | self.sp_mc[n] as u16;
        // A φ2 access within 3 cycles of BA falling still has AEC with the CPU and reads
        // $FF, like the c-accesses (spriteenable2: DMA started only in cycle 56).
        let v = if shift != 8 && self.ba_cycles <= 3 {
            0xFF
        } else {
            mem.read(addr)
        };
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

    /// Cycles 55/56 (NTSC 56/57): start DMA for enabled sprites whose Y matches.
    fn sprite_dma_check(&mut self) {
        let start = self.regs[0x15] & self.sprite_y_match() & !self.sp_dma;
        if start == 0 {
            return;
        }
        self.sp_dma |= start;
        for (n, mb) in self.sp_mcbase.iter_mut().enumerate() {
            if start & (1 << n) != 0 {
                *mb = 0;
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
                    }
                }
            }
        }
    }

    fn vertical_border_check(&mut self) {
        let rsel = self.ctrl1() & 0x08 != 0;
        let (top, bottom) = if rsel { (0x33, 0xFB) } else { (0x37, 0xF7) };
        let vb = if self.raster_y == bottom {
            true
        } else if self.raster_y == top && self.den() {
            false
        } else {
            return;
        };
        if vb != self.vert_border {
            self.flush();
            self.vert_border = vb;
        }
    }

    /// Light pen input level after the CPU access of this cycle (`true` = low).
    /// The falling edge latches the beam position of the next cycle once per frame and
    /// raises ILP. The latch is blocked in the last line from cycle 1 on and re-armed
    /// after the CPU access of line 0, cycle 1; an input low at that point latches at
    /// once with X = [`LP_REARM_X`] (split-tests/lightpen 6569 dump: X/2 = $D1 for
    /// every pulse that covers the re-arm, $D2 for an edge one cycle later).
    #[inline]
    pub fn set_lightpen(&mut self, mut low: bool) {
        if self.pen_hold != 0 {
            self.pen_hold -= 1;
            low = true;
        }
        if low && !self.lp_low && !self.lp_triggered {
            let off = if self.model.is_hmos() {
                LP_X_OFFSET_8565
            } else {
                LP_X_OFFSET
            };
            let x = self.t.x_at(self.cycle, off);
            // Latched with the next cycle's position: after the last cycle the next line.
            let y = if self.cycle == self.t.cycles {
                self.line + 1
            } else {
                self.raster_y
            };
            self.lightpen_latch(x, y);
        }
        self.lp_low = low;
    }

    /// Line 0, cycle 1, after the CPU access (see [`Self::set_lightpen`]).
    #[cold]
    fn lightpen_rearm(&mut self) {
        self.lp_triggered = false;
        if self.lp_low {
            self.lightpen_latch(LP_REARM_X, 0);
        }
    }

    /// Attach (or remove) a light pen device at framebuffer column `col`, raster line
    /// `line`. It fires when the beam draws that pixel with a color of luma level
    /// (0..32, see [`palette::luma_level`]) of at least `min_luma`: the LP input goes low
    /// for the rest of that cycle and [`PEN_PULSE`] more (wired-AND with CIA1 PB4) and, on a falling edge with the
    /// latch armed, latches X/2 and Y of the pen's own position – the pen's latency is
    /// taken as zero, like x64sc's pens with a button on Up/Left (black-box).
    ///
    /// [`palette::luma_level`]: super::palette::luma_level
    /// Latch offset of the pen kind: the device reports (dx, dy) away from the pixel
    /// that triggers it.
    pub fn set_pen_offset(&mut self, dx: i16, dy: i16) {
        self.pen_off = (dx, dy);
    }

    pub fn set_pen(&mut self, pen: Option<(u16, u16, u8)>) {
        self.pen_cycle = 0;
        if let Some((col, line, min_luma)) = pen {
            let (col, line) = (col % self.t.fb_width as u16, line % self.t.lines);
            // Cycle c draws columns (c−1)·8−4 ..= (c−1)·8+3 (see `store`); the last
            // four columns belong to cycle 1 of the next line.
            let c = (col + 4) / 8 + 1;
            (self.pen_cycle, self.pen_draw_line) = if c > self.t.cycles as u16 {
                (1, (line + 1) % self.t.lines)
            } else {
                (c as u8, line)
            };
            self.pen_col = col;
            self.pen_line = line;
            self.pen_min_luma = min_luma;
        }
    }

    /// The beam has just drawn the pen's pixel (end of φ2 of its cycle).
    #[cold]
    fn pen_sense(&mut self) {
        let i = self.pen_line as usize * self.t.fb_width + self.pen_col as usize;
        // Cycle 1 of line 0 has already swapped the frame buffers.
        let buf = if self.line == 0 && self.pen_line != 0 {
            &self.last_frame
        } else {
            &self.fb
        };
        if super::palette::luma_level(buf[i]) < self.pen_min_luma {
            return;
        }
        if !self.lp_low && !self.lp_triggered {
            let (dx, dy) = self.pen_off;
            let w = self.t.fb_width as i32;
            let col = (self.pen_col as i32 + dx as i32).rem_euclid(w);
            let x = self.t.x_of_col(col as usize) as i32;
            let y = (self.pen_line as i32 + dy as i32).rem_euclid(self.t.lines as i32);
            self.lightpen_latch(x as u16, y as u16);
        }
        self.lp_low = true;
        self.pen_hold = PEN_PULSE;
    }

    #[cold]
    fn lightpen_latch(&mut self, x: u16, y: u16) {
        self.lp_triggered = true;
        self.lpx = (x >> 1) as u8;
        self.lpy = y as u8;
        self.irq_latch |= 0x08;
    }

    /// Render the current cycle's window X(c−1, 4)..X(c, 3) into the framebuffer.
    ///
    /// Runs after the CPU access, so every register write of this cycle is seen from
    /// the window's first pixel (colors excepted, see [`Self::resolve_colors`]). Registers
    /// only change between windows, so mode, colors and border edges are resolved once.
    /// The window starts at X ≡ 0 (mod 8), so pixel `i` has `x & 7 == i`: the byte
    /// fetched in the previous cycle was armed before pixel 0 and is loaded into the
    /// shift register at pixel XSCROLL. The window is shifted out in two runs around
    /// that load; sprites and the border are laid over the result.
    fn draw(&mut self) {
        self.flush();
        self.dirty = false;
        let ctrl1 = self.ctrl1();
        let ctrl2 = self.ctrl2();
        // The shift register loads at the pixel whose X & 7 equals XSCROLL (an XSCROLL
        // write acts from the next window on, border-bm-ysh2).
        let load_at = self.xscroll as usize;
        let mode = ((ctrl1 >> 4) & 0x06) | ((ctrl2 >> 4) & 0x01); // ECM BMM MCM
        let cols = if self.col_split {
            COLOR_CODES
        } else {
            self.col_b
        };
        let border = cols[0] as u64 * 0x0101_0101_0101_0101;
        let cycle = self.cycle as usize;

        // Border edges inside this window (8 = none).
        let (left_at, right_at) = self.t.border_edges[(ctrl2 >> 3) as usize & 1][cycle];
        let (left_at, right_at) = (left_at as usize, right_at as usize);

        // Sprites starting or shifting in this window.
        // Sprite whose s-accesses run in this cycle (`load_p`: first cycle, `load_s`:
        // second cycle).
        let slot = self.t.sprite_slot[cycle];
        let (load_p, load_s) = if slot == NO_SPRITE {
            (0, 0)
        } else {
            let bit = (1u8 << (slot & 7)) & self.sp_dma;
            if slot & 8 == 0 { (bit, 0) } else { (0, bit) }
        };
        let sp_starts = if self.sp_armed != 0 {
            let (late, gone) = if cycle == self.t.sp_load as usize {
                (self.sp_new, self.sp_gone)
            } else {
                (0, 0)
            };
            self.sprite_starts(self.t.window_x[cycle], load_p, load_s, late, gone)
        } else {
            0
        };
        let sprites = self.sp_shifting != 0 || sp_starts != 0;
        if cycle == self.t.sp_load as usize {
            self.sp_armed &= !self.sp_gone;
        }

        let mut out;
        if self.main_border && left_at == 8 && !sprites {
            // Whole window in the border: only advance the sequencer.
            out = border;
            self.advance_hidden(mode, load_at);
            self.gmode = mode;
            if self.layers.is_some() {
                self.store_layers(0, 0xFF, 8, 8);
            }
        } else {
            let fg;
            (out, fg) = self.draw_gfx(mode, load_at, left_at, &cols);
            if let Some(l) = &mut self.layers {
                (l.sp_draw, l.sp_hits) = (0, 0);
            }
            if sprites {
                out = self.draw_sprites(out, fg, sp_starts, load_p, load_s, &cols);
            }
            let border_before = self.main_border;
            out = self.border_overlay(out, left_at, right_at, border);
            if self.layers.is_some() {
                self.store_layers(fg, border_before as u8, left_at, right_at);
            }
        }
        if self.col_split {
            out = self.resolve_colors(out);
            self.col_a = self.col_b;
            self.col_split = false;
            self.col_written.0 = 0;
        }
        self.store(out);

        // Arm this cycle's g-access for the next window (its pixel 0).
        if !self.gfetch.is_none() {
            self.glatch = std::mem::replace(&mut self.gfetch, GData::NONE);
        }
        if self.xs_pend {
            self.xs_pend = false;
            self.xscroll = self.regs[0x16] & 7;
        }
        if self.sp_reg_pend {
            self.sprite_reg_step();
        }
    }

    /// Main border flip-flop over the window: pixels in the border get `border`.
    #[inline]
    fn border_overlay(&mut self, out: u64, left_at: usize, right_at: usize, border: u64) -> u64 {
        if left_at < 8 || right_at < 8 || self.main_border {
            let mut mask = 0u64;
            for i in 0..8 {
                if i == right_at {
                    self.main_border = true;
                } else if i == left_at && !self.vert_border {
                    self.main_border = false;
                }
                if self.main_border {
                    mask |= 0xFF << (8 * i);
                }
            }
            (out & !mask) | (border & mask)
        } else {
            out
        }
    }

    /// Render the deferred windows (see [`Self::pend_from`]). Must run before anything
    /// that reads the framebuffer of the current frame directly.
    #[inline]
    pub fn flush(&mut self) {
        if self.pend_from != 0 {
            self.flush_pending();
        }
    }

    /// The deferred windows, like [`Self::draw`] without sprites, color splits or
    /// pending register steps: registers are the same for all of them (a write
    /// flushes first) and so is the vertical border flip-flop.
    #[inline(never)]
    fn flush_pending(&mut self) {
        let (from, to) = (self.pend_from as usize, self.pend_to as usize);
        self.pend_from = 0;
        let ctrl1 = self.ctrl1();
        let ctrl2 = self.ctrl2();
        let load_at = self.xscroll as usize;
        let mode = ((ctrl1 >> 4) & 0x06) | ((ctrl2 >> 4) & 0x01);
        let cols = self.col_b;
        let border = cols[0] as u64 * 0x0101_0101_0101_0101;
        let edges = &self.t.border_edges[(ctrl2 >> 3) as usize & 1];
        let row = self.pend_line as usize * self.t.fb_width;
        // XSCROLL 0 in a valid non-ECM mode: a window inside the display shows exactly
        // the byte armed for it.
        let whole = load_at == 0 && mode & 0b100 == 0;
        let bg = [cols[1], cols[2], cols[3], cols[4]];
        for (cycle, &(left_at, right_at)) in edges.iter().enumerate().take(to + 1).skip(from) {
            let (left_at, right_at) = (left_at as usize, right_at as usize);
            let out = if whole
                && !self.main_border
                && left_at == 8
                && right_at == 8
                && !self.gfx_blank
                && !self.glatch.is_none()
            {
                self.whole_byte(mode, &bg)
            } else if self.main_border && left_at == 8 {
                self.advance_hidden(mode, load_at);
                border
            } else {
                let (out, _) = self.draw_gfx(mode, load_at, left_at, &cols);
                self.border_overlay(out, left_at, right_at, border)
            };
            // Deferred windows never include cycle 1: no line or frame straddle.
            let base = row + (cycle - 1) * 8;
            self.fb[base - 4..base + 4].copy_from_slice(&out.to_le_bytes());
            let g = self.pend_g[cycle];
            if !g.is_none() {
                self.glatch = g;
            }
        }
    }

    /// [`Self::draw_gfx`] for a window that loads the armed byte at pixel 0 (XSCROLL 0)
    /// in a valid mode without ECM, outside the border: the output is that byte alone.
    #[inline]
    fn whole_byte(&mut self, mode: u8, bg: &[u8; 4]) -> u64 {
        let g = self.glatch.0 as u8;
        let c = (self.glatch.0 >> 8) as u16;
        self.glatch = GData::NONE;
        self.shift_c = c;
        self.shifter = 0;
        self.mc_phase = false;
        let (pal, mc) = Self::colors(mode, c, bg);
        if mc {
            self.mc_pair = g & 3;
            let mut out = 0u64;
            for k in 0..4 {
                let p = pal[((g >> (6 - 2 * k)) & 3) as usize] as u64;
                out |= (p * 0x0101) << (16 * k);
            }
            out
        } else {
            (SPREAD_REV[g as usize] * (pal[0] ^ pal[1]) as u64)
                ^ (pal[0] as u64 * 0x0101_0101_0101_0101)
        }
    }

    /// Graphics sequencer output for the window (pixel i in byte i) and its foreground
    /// bits (bit i).
    #[inline]
    fn draw_gfx(&mut self, mode: u8, load_at: usize, left_at: usize, cols: &[u8; 16]) -> (u64, u8) {
        let c_before = self.shift_c;
        let bg = [cols[1], cols[2], cols[3], cols[4]];
        let mut out = 0u64;
        let fg: u8;
        if mode != self.gmode {
            let g = self.gmode;
            let (out, fg, old) = self.draw_gfx_split(g, mode, load_at, &bg);
            return self.blank(left_at, c_before, old, &bg, out, fg);
        }
        let (pal0, mc0) = Self::colors(mode, self.shift_c, &bg);
        let (pal1, mc1) = match self.glatch.get() {
            Some((_, c)) if load_at < 8 => Self::colors(mode, c, &bg),
            _ => (pal0, mc0),
        };
        if !mc0 && !mc1 {
            // Hires: pixels 0..load_at come from the old byte, the rest from the new one.
            let old = self.shifter;
            let bits = if load_at < 8 && self.load_shifter() {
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
            let (o0, f0) = self.shift_out(0, load_at.min(8), mc0, &pal0);
            if load_at < 8 {
                self.load_shifter();
                let (o1, f1) = self.shift_out(load_at, 8, mc1, &pal1);
                out = o0 | o1;
                fg = f0 | f1;
            } else {
                (out, fg) = (o0, f0);
            }
        }
        self.blank(left_at, c_before, mode, &bg, out, fg)
    }

    /// Apply the vertical border's sequencer blanking to a window's output.
    #[inline]
    fn blank(
        &mut self,
        left_at: usize,
        c_before: u16,
        mode: u8,
        bg: &[u8; 4],
        out: u64,
        fg: u8,
    ) -> (u64, u8) {
        if left_at < 8 {
            self.gfx_blank = self.vert_border;
        }
        if self.gfx_blank {
            // Blanked by the vertical border flip-flop: background color of the c-data
            // that was in the sequencer before (visible where the main border is open).
            self.shift_c = c_before;
            let pal0 = Self::colors(mode, c_before, bg).0;
            (pal0[0] as u64 * 0x0101_0101_0101_0101, 0)
        } else {
            (out, fg)
        }
    }

    /// Window in which the mode bits changed, pixel by pixel (videomode, modesplit, real
    /// 6569 references; [`ModeTiming`] per chip family). Rising bits act faster than
    /// falling ones: on the 6569 ECM/BMM set act from pixel 4, cleared from pixel 6 (BMM
    /// cleared with ECM staying set: pixel 5). MCM switches the sequencer at pixel 4: when
    /// set, pixels 4-6 show the high bit alone as a pair and pixel 6 starts the pair
    /// phase; when cleared, the second pixel of each pair up to pixel 6 repeats the bit
    /// before it (out of an invalid mode up to `hold_invalid`). For the black output of
    /// the invalid modes MCM counts from pixel 4 when set and from pixel 5 when cleared,
    /// BMM from pixel 5 when cleared. On the HMOS chips ECM/BMM reach into the next
    /// window: `gmode` carries the switch ([`GMODE_CARRY`]) and the next window comes
    /// here again with pixel numbers 8-15. Returns the output, its foreground bits and
    /// the mode before the switch.
    #[cold]
    fn draw_gfx_split(&mut self, g: u8, new: u8, load_at: usize, bg: &[u8; 4]) -> (u64, u8, u8) {
        let (old, base, mut was_mc) = if g & GMODE_CARRY == 0 {
            (g, 0, false)
        } else if (g >> 3) & 7 == new {
            (g & 7, 8, g & GMODE_WAS_MC != 0)
        } else {
            // A new write while the last switch was still in progress: it starts from
            // the mode the last one switched to.
            ((g >> 3) & 7, 0, false)
        };
        let hmos = self.model.is_hmos();
        let t = if hmos { &MODE_HMOS } else { &MODE_NMOS };
        let set = new & !old;
        let clr = old & !new;
        // Value of mode bit `bit` at pixel `j` of the write window.
        let at = |j: usize, bit: u8, on: usize, off: usize| {
            let p = if set & bit != 0 {
                on
            } else if clr & bit != 0 {
                off
            } else {
                0
            };
            if j < p { old & bit } else { new & bit }
        };
        let bmm_off = if old & new & 0b100 != 0 {
            t.bmm.2
        } else {
            t.bmm.1
        };
        let mut out = 0u64;
        let mut fg = 0u8;
        let mut hold = 0u8;
        for i in 0..8 {
            let j = base + i;
            if i == load_at {
                self.load_shifter();
            }
            let em = at(j, 0b100, t.ecm.0, t.ecm.1) | at(j, 0b010, t.bmm.0, bmm_off);
            let mcm = at(j, 0b001, 4, 4);
            let black_at = |j: usize| {
                at(j, 0b100, t.ecm.0, t.ecm.1) != 0
                    && (at(j, 0b010, t.bmm.0, t.bmm_black_off) != 0
                        || at(j, 0b001, t.mcm_black.0, t.mcm_black.1) != 0)
            };
            let black = black_at(j);
            // Last black pixel of a switch reaching into the next window (HMOS), when
            // the shifter loads there.
            let black_end = t.fg_early && j == 8 && load_at == 0 && black && !black_at(9);
            let (pal, mc) = Self::colors(em | mcm, self.shift_c, bg);
            if j == 4 {
                was_mc = clr & 1 != 0 && Self::multicolor(old, self.shift_c);
            }
            let b = if mc {
                if set & 1 != 0 && (4..=6).contains(&j) {
                    // MCM just set: pixels 4-6 show the high bit alone as a pair (low
                    // bit still 0), pixel 6 starts the pair phase, so 7 holds it
                    // (modesplit, real-6569 breadbin reference).
                    self.mc_pair = (self.shifter >> 7) << 1;
                    if j == 6 {
                        self.mc_phase = false;
                    }
                } else if !self.mc_phase {
                    self.mc_pair = self.shifter >> 6;
                }
                self.mc_pair
            } else if was_mc
                && self.mc_phase
                && (j <= 6 || (j <= t.hold_invalid && old & 0b100 != 0))
            {
                // Pixel pairs after a multicolor character: the second pixel of each
                // pair up to pixel 6 repeats the bit before it (videomode-v/-y/1/-z;
                // odd XSCROLL: pixels 4 and 6, modesplit).
                hold
            } else {
                self.shifter >> 7
            };
            hold = self.shifter >> 7;
            self.shifter <<= 1;
            self.mc_phase = !self.mc_phase;
            let f = b >> (mc as u8);
            let px = if !black {
                pal[b as usize]
            } else if black_end && f != 0 {
                Self::colors(new, self.shift_c, bg).0[b as usize]
            } else {
                0
            };
            out |= (px as u64) << (8 * i);
            fg |= f << i;
        }
        self.gmode = if hmos && base == 0 {
            // The switch reaches into the next window, which must not be deferred.
            self.dirty = true;
            GMODE_CARRY | if was_mc { GMODE_WAS_MC } else { 0 } | new << 3 | old
        } else {
            new
        };
        (out, fg, old)
    }

    /// Sequencer state after a window without output (whole window in the border).
    #[inline]
    fn advance_hidden(&mut self, mode: u8, load_at: usize) {
        let latched = if load_at < 8 {
            self.glatch.take()
        } else {
            None
        };
        match latched {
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
            // Nothing to shift: the phase is unchanged after 8 pixels, the pair empty.
            None if self.shifter == 0 => {
                if Self::multicolor(mode, self.shift_c) {
                    self.mc_pair = 0;
                }
            }
            None => self.advance(8, Self::multicolor(mode, self.shift_c)),
        }
    }

    /// Write the window's pixels to the framebuffer: columns (c−1)·8 − 4 .. (c−1)·8 + 3
    /// of the line, the first half of cycle 1's window ends the previous line.
    #[inline]
    fn store(&mut self, out: u64) {
        let base = self.line as usize * self.t.fb_width + (self.cycle as usize - 1) * 8;
        let px = out.to_le_bytes();
        if base >= 4 {
            self.fb[base - 4..base + 4].copy_from_slice(&px);
        } else {
            self.new_frame(&px);
        }
    }

    /// Layer map (#133) on or off. While on, every window is drawn directly (no
    /// deferred line batching) – slower, the pixels stay the same.
    pub fn set_layers(&mut self, on: bool) {
        self.flush();
        self.layers = on.then(|| {
            let n = self.t.fb_len();
            Box::new(LayerMaps {
                cur: vec![layer::BORDER; n].into_boxed_slice(),
                last: vec![layer::BORDER; n].into_boxed_slice(),
                sp_draw: 0,
                sp_hits: 0,
            })
        });
    }

    /// Layer of every pixel of [`Vic::last_frame`] (see [`layer`]), when on.
    pub fn last_layers(&self) -> Option<&[u8]> {
        self.layers.as_ref().map(|l| &l.last[..])
    }

    /// Layers of the window just drawn: `fg` = foreground bits, `border` = the main
    /// border flip-flop before the window (0xFF: the whole window is border),
    /// `left_at`/`right_at` = its edges as in [`Self::border_overlay`].
    #[cold]
    fn store_layers(&mut self, fg: u8, border: u8, left_at: usize, right_at: usize) {
        let base = self.line as usize * self.t.fb_width + (self.cycle as usize - 1) * 8;
        let vert = self.vert_border;
        let Some(l) = &mut self.layers else {
            return;
        };
        let mut px = [0u8; 8];
        let mut in_border = border != 0;
        for (i, p) in px.iter_mut().enumerate() {
            if border != 0xFF {
                if i == right_at {
                    in_border = true;
                } else if i == left_at && !vert {
                    in_border = false;
                }
            }
            let hits = (l.sp_hits >> (8 * i)) as u8;
            *p = if in_border {
                layer::BORDER
            } else if (l.sp_draw >> (8 * i)) as u8 != 0 && hits != 0 {
                layer::SPRITE + hits.trailing_zeros() as u8
            } else if fg & (1 << i) != 0 {
                layer::FOREGROUND
            } else {
                layer::BACKGROUND
            };
        }
        if base >= 4 {
            l.cur[base - 4..base + 4].copy_from_slice(&px);
        } else {
            // Cycle 1 of line 0 straddles the frames like `new_frame`.
            let n = l.cur.len();
            l.cur[n - 4..].copy_from_slice(&px[..4]);
            std::mem::swap(&mut l.cur, &mut l.last);
            l.cur[..4].copy_from_slice(&px[4..]);
        }
    }

    /// Cycle 1 of line 0: finish the frame with the window's first half, swap buffers.
    #[cold]
    fn new_frame(&mut self, px: &[u8; 8]) {
        let n = self.fb.len();
        self.fb[n - 4..].copy_from_slice(&px[..4]);
        self.frame += 1;
        std::mem::swap(&mut self.fb, &mut self.last_frame);
        self.fb[..4].copy_from_slice(&px[4..]);
    }

    /// Stamp of the current cycle (unique per cycle; only compared for equality).
    #[inline]
    fn cycle_stamp(&self) -> u32 {
        (self.frame as u32) << 16 | (self.line as u32) << 7 | self.cycle as u32
    }

    /// Stamps of the current and the next cycle, for [`Self::coll_clr`].
    #[cold]
    fn clear_stamps(&self) -> (u32, u32) {
        let now = self.cycle_stamp();
        let next = if self.cycle < self.t.cycles {
            now + 1
        } else if self.line + 1 < self.t.lines {
            ((self.frame as u32) << 16 | (self.line as u32 + 1) << 7) + 1
        } else {
            // Line 0 cycle 1 still has the old frame number when sprites are drawn.
            (self.frame as u32) << 16 | 1
        };
        (now, next)
    }

    /// Sprite register writes reach the sequencers at the end of the window ($D01B-$D01D
    /// already from [`SP_MODE_PIXEL`] on in [`Self::draw_sprites`]).
    #[cold]
    fn sprite_reg_step(&mut self) {
        self.sp_reg_pend = false;
        self.sp_pri = self.regs[0x1B];
        self.sp_mcm = self.regs[0x1C];
        self.sp_xexp = self.regs[0x1D];
        let msb = self.regs[0x10];
        for n in 0..8 {
            self.sp_x[n] = self.regs[2 * n] as u16 | (((msb >> n) & 1) as u16) << 8;
        }
    }

    /// Replace the placeholder colors of a split window: pixel 0 from `col_a`, 1-7 from
    /// `col_b` (colors written in cycle c show from X(c−1, 5): `colorsplit` real-HW
    /// reference, lp-trigger/test1).
    #[cold]
    fn resolve_colors(&self, out: u64) -> u64 {
        let mut px = out.to_le_bytes();
        for (i, p) in px.iter_mut().enumerate() {
            if *p >= 16 {
                let k = (*p - 16) as usize;
                *p = if i >= 1 || self.model == VicModel::Mos8565Early {
                    self.col_b[k]
                } else if self.col_written.0 & (1 << k) != 0 {
                    // The 8565's grey dot: the first pixel of a written color register
                    // shows light grey (greydot 8565 reference).
                    0x0F
                } else {
                    self.col_a[k]
                };
            }
        }
        u64::from_le_bytes(px)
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
                }
                self.shifter <<= 1;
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
    fn sprite_starts(&self, x0: u16, load_p: u8, load_s: u8, late: u8, gone: u8) -> u32 {
        let mut r = 0u32;
        let special = load_p | load_s | late | gone;
        let wrap = self.t.x_wrap;
        let mut armed = self.sp_armed;
        while armed != 0 {
            let n = armed.trailing_zeros() as usize;
            armed &= armed - 1;
            let sx = self.sp_x[n];
            if special & (1 << n) == 0 {
                // Plain case: the window starts at X ≡ 0 (mod 8) and ends before
                // the wrap, so the start lies inside it iff the X bits above 2 match
                // (sx < wrap: the PAL X counter never reaches $1F8-$1FF).
                if sx & !7 == x0 && sx < wrap {
                    r |= 1 << n | ((sx & 7) as u32) << (8 + 3 * n);
                }
                continue;
            }
            let off = (sx + wrap - x0) % wrap;
            // No start while the shift register is being loaded (x64sc sweep).
            let (first, end) = if load_p & (1 << n) != 0 {
                (0, 3)
            } else if load_s & (1 << n) != 0 {
                (7, 8)
            } else if late & (1 << n) != 0 {
                // Display switched on in cycle 58: from X(58, 0) = $164 on.
                (4, 8)
            } else {
                // Display switched off in cycle 58: up to X(58, 0); sprite 0, whose
                // p-access runs in this cycle, only up to X = $161 (spritegap3, 6569
                // references and x64sc).
                (0, if n == 0 { 2 } else { 4 })
            };
            if (first..end).contains(&off) && sx < wrap {
                r |= 1 << n | (off as u32) << (8 + 3 * n);
            }
        }
        r
    }

    /// Sprite sequencers, priorities and collisions for the 8 pixels `out` with
    /// foreground bits `fg`; `starts` from [`Self::sprite_starts`].
    ///
    /// While a sprite's s-accesses load its shift register (pixels 2-7 of the first
    /// s-access cycle's window and 0-1 of the second's: X = 354..361 for sprite 0), a
    /// sprite still shifting holds its current pixel; at pixel 2 of the second window
    /// it stops (demusinterruptus, x64sc sweep over the sprite X position).
    #[allow(clippy::too_many_arguments)]
    fn draw_sprites(
        &mut self,
        mut out: u64,
        fg: u8,
        starts: u32,
        load_p: u8,
        load_s: u8,
        cols: &[u8; 16],
    ) -> u64 {
        // Sprite-major: each sprite's 8 pixels first (2-bit values, byte i = pixel i),
        // merged per pixel afterwards. Sprites don't interact inside a window.
        let pend = self.sp_reg_pend;
        let (mcm_new, xexp_new) = (self.regs[0x1C], self.regs[0x1D]);
        // Byte i: sprites with a pixel at i; colors of the lowest-numbered one.
        let mut hits = 0u64;
        let mut color = 0u64;
        // Byte masks (0x01 per pixel): any sprite, two or more sprites, and the
        // topmost sprite's priority bit (behind the foreground).
        let mut any_all = 0u64;
        let mut multi = 0u64;
        let mut top_behind = 0u64;
        // Priority bits per pixel: $D01B pending from SP_MODE_PIXEL on.
        const LO: u64 = 0x0101_0101_0101_0101;
        let pri_new_px = LO << (8 * SP_MODE_PIXEL);
        let (pri_old, pri_new) = if pend {
            (self.sp_pri, self.regs[0x1B])
        } else {
            (self.sp_pri, self.sp_pri)
        };
        let mut cand = self.sp_shifting | starts as u8;
        while cand != 0 {
            let n = 7 - cand.leading_zeros() as usize;
            let bit = 1u8 << n;
            cand &= !bit;
            let start = if starts & bit as u32 != 0 {
                ((starts >> (8 + 3 * n)) & 7) as usize
            } else {
                8
            };
            let mut mcm = self.sp_mcm & bit != 0;
            let mut xexp = self.sp_xexp & bit != 0;
            let mut shifting = self.sp_shifting & bit != 0;
            let mut xff = self.sp_xff & bit != 0;
            let mut b = self.sp_pos[n];
            let mut armed = self.sp_armed & bit != 0;
            let mut vals = 0u64;
            let quiet =
                !pend && (load_s | load_p | self.sp_pairs.odd) & bit == 0 && start == 8 && shifting;
            // Pixel k shows bit b + k, or b + (k + xff) / 2 with MxXE.
            let shifts = if xexp { 4 } else { 8 };
            if quiet && (b + shifts < 24 || (b + shifts == 24 && !(xexp && xff))) {
                let sh = self.sp_shift[n];
                if !mcm && !xexp {
                    let byte = (sh >> (16 - b as u32)) as u8;
                    vals = SPREAD_REV[byte as usize] << 1;
                } else {
                    for k in 0..8u8 {
                        let p = if xexp {
                            b + ((k + xff as u8) >> 1)
                        } else {
                            b + k
                        };
                        let v = if mcm {
                            (sh >> (22 - 2 * (p >> 1) as u32)) & 3
                        } else {
                            ((sh >> (23 - p as u32)) & 1) << 1
                        };
                        vals |= (v as u64) << (8 * k);
                    }
                }
                b += shifts;
                shifting = b < 24;
                // Eight toggles with MxXE; without it the flip-flop stays clear.
                xff &= xexp;
            } else if self.sp_pairs.odd & bit != 0 || (pend && (mcm_new ^ self.sp_mcm) & bit != 0) {
                let mut r = SpRun {
                    b,
                    xff,
                    shifting,
                    armed,
                    vals: 0,
                };
                self.sprite_pairs(n, start, load_s, load_p, pend, mcm, xexp, &mut r);
                (b, xff, shifting, armed, vals) = (r.b, r.xff, r.shifting, r.armed, r.vals);
            } else {
                for i in 0..8usize {
                    if i == SP_MODE_PIXEL as usize && pend {
                        mcm = mcm_new & bit != 0;
                        xexp = xexp_new & bit != 0;
                    }
                    let hold = (if i < 2 { load_s } else { load_p }) & bit != 0;
                    if i == 2 && load_s & bit != 0 {
                        shifting = false;
                    }
                    if i == start {
                        self.sp_shift[n] = self.sp_data[n];
                        b = 0;
                        xff = false;
                        shifting = true;
                        armed = false;
                    }
                    if !shifting {
                        continue;
                    }
                    let sh = self.sp_shift[n];
                    let v = if mcm {
                        let pair = (sh >> (22 - 2 * (b >> 1) as u32)) & 3;
                        // A held multicolor pair loses its second bit (spritefetchbug
                        // test-136-2a, 6569: %01 -> %00, %11 -> %10).
                        if hold { pair & 2 } else { pair }
                    } else {
                        ((sh >> (23 - b as u32)) & 1) << 1
                    };
                    // With MxXE the expansion flip-flop lets every second pixel shift.
                    xff = xexp && !xff;
                    // No shift while the shift register is being loaded.
                    if !xff && !hold {
                        b += 1;
                        if b >= 24 {
                            shifting = false;
                        }
                    }
                    vals |= (v as u64) << (8 * i);
                }
            }
            self.sp_pos[n] = b;
            self.sp_shifting = (self.sp_shifting & !bit) | (shifting as u8) << n;
            self.sp_xff = (self.sp_xff & !bit) | (xff as u8) << n;
            self.sp_armed = (self.sp_armed & !bit) | (armed as u8) << n;
            if vals == 0 {
                continue;
            }
            // Per-byte masks: nonzero pixels, and pixels with value 1/2/3.
            let b0 = vals & LO;
            let b1 = (vals >> 1) & LO;
            let any = b0 | b1;
            hits |= any << n;
            multi |= any_all & any;
            any_all |= any;
            let c = ((b0 & !b1) * cols[5] as u64)
                | ((b1 & !b0) * cols[7 + n] as u64)
                | ((b0 & b1) * cols[6] as u64);
            let m = any * 0xFF;
            // Lower sprite numbers win: they are merged last.
            color = (color & !m) | c;
            let behind = (if pri_old & bit != 0 {
                !pri_new_px & LO
            } else {
                0
            }) | (if pri_new & bit != 0 { pri_new_px } else { 0 });
            top_behind = (top_behind & !any) | (behind & any);
        }
        if hits == 0 {
            return out;
        }
        let fg_px = SPREAD[fg as usize];
        // Only the topmost sprite's priority bit counts.
        let draw = (any_all & !(top_behind & fg_px)) * 0xFF;
        out = (out & !draw) | (color & draw);
        if let Some(l) = &mut self.layers {
            (l.sp_draw, l.sp_hits) = (draw, hits);
        }
        let ss = hits & (multi * 0xFF);
        let sb = hits & (fg_px * 0xFF);
        if ss | sb != 0 {
            let fold = |x: u64| {
                let x = x | x >> 16;
                let x = x | x >> 8;
                [x as u8, (x >> 32) as u8]
            };
            self.collide(fold(ss), fold(sb));
        }
        out
    }

    /// Per-pixel sprite sequencer with the multicolor pair state ([`SpPairs`]): only for
    /// a sprite whose MxMC bit changes in this window or whose pair state is not
    /// canonical (the plain loop in [`Self::draw_sprites`] covers everything else).
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sprite_pairs(
        &mut self,
        n: usize,
        start: usize,
        load_s: u8,
        load_p: u8,
        pend: bool,
        mut mcm: bool,
        mut xexp: bool,
        r: &mut SpRun,
    ) {
        let bit = 1u8 << n;
        let (mcm_new, xexp_new) = (self.regs[0x1C], self.regs[0x1D]);
        let SpRun {
            mut b,
            mut xff,
            mut shifting,
            mut armed,
            mut vals,
        } = *r;
        // Bit i of the shift register (zeros after the last one).
        let sbit = |sh: u32, i: u8| -> u8 {
            if i < 24 {
                ((sh >> (23 - i as u32)) & 1) as u8
            } else {
                0
            }
        };
        // Multicolor pair sequencer: the flip-flop `ff` toggles on every shift
        // clock in multicolor mode, the latch loads a pair at each pair start.
        let p = &self.sp_pairs;
        let mut hp = p.hpend & bit != 0;
        let (mut ff, mut latch) = if p.odd & bit != 0 {
            (p.ff & bit != 0, p.latch[n])
        } else if mcm {
            let a = b & !1;
            let sh = self.sp_shift[n];
            (b & 1 != 0, sbit(sh, a) << 1 | sbit(sh, a + 1))
        } else {
            (false, 0)
        };
        let hmos = self.model.is_hmos();
        for i in 0..8usize {
            let mut up = false;
            if i == SP_MODE_PIXEL as usize && pend {
                let m = mcm_new & bit != 0;
                if m && !(mcm || hp) {
                    up = true;
                } else if !m && mcm {
                    hp = true;
                } else if m {
                    hp = false;
                }
                mcm = m;
                xexp = xexp_new & bit != 0;
            }
            let hold = (if i < 2 { load_s } else { load_p }) & bit != 0;
            if i == 2 && load_s & bit != 0 {
                shifting = false;
            }
            if i == start {
                self.sp_shift[n] = self.sp_data[n];
                b = 0;
                xff = false;
                shifting = true;
                armed = false;
                ff = false;
                hp = false;
            }
            if !shifting {
                hp = false;
                ff = false;
                continue;
            }
            let sh = self.sp_shift[n];
            // Second pixel of an X-expanded bit.
            let h1 = xexp && xff;
            // MC → hires: the 8565 switches at a pair start, otherwise (and
            // always on the 6569) only after the next shift clock.
            if hp && hmos && !ff && !h1 {
                hp = false;
            }
            let mc = mcm || hp;
            if up {
                // Hires → MC: a pair starts at the switch pixel. Its low bit is
                // lost on the 6569, on the 8565 on an expanded bit's 2nd pixel.
                ff = false;
                let lo = if hmos && !h1 { sbit(sh, b + 1) } else { 0 };
                latch = sbit(sh, b) << 1 | lo;
            } else if mc && !ff && !h1 {
                latch = sbit(sh, b) << 1 | sbit(sh, b + 1);
            }
            let v = if mc {
                // A held multicolor pair loses its second bit (spritefetchbug
                // test-136-2a, 6569: %01 -> %00, %11 -> %10).
                if hold { latch & 2 } else { latch }
            } else {
                sbit(sh, b) << 1
            };
            // With MxXE the expansion flip-flop lets every second pixel shift.
            xff = xexp && !xff;
            // No shift while the shift register is being loaded.
            if !xff && !hold {
                if mc {
                    ff = !ff;
                }
                if hp {
                    hp = false;
                    ff = false;
                }
                b += 1;
                // A multicolor pair started on an odd bit still shows its
                // second half.
                if b >= 24 && !(mc && ff) {
                    shifting = false;
                }
            }
            vals |= (v as u64) << (8 * i);
        }
        // Canonical again (pair phase aligned, latch = aligned pair)?
        let canon = !shifting
            || (!hp
                && if mcm {
                    let a = b & !1;
                    ff == (b & 1 != 0)
                        && latch == sbit(self.sp_shift[n], a) << 1 | sbit(self.sp_shift[n], a + 1)
                } else {
                    !ff
                });
        let p = &mut self.sp_pairs;
        p.odd = (p.odd & !bit) | ((!canon) as u8) << n;
        p.ff = (p.ff & !bit) | (ff as u8) << n;
        p.hpend = (p.hpend & !bit) | (hp as u8) << n;
        p.latch[n] = latch;
        *r = SpRun {
            b,
            xff,
            shifting,
            armed,
            vals,
        };
    }

    /// Latch collisions (seen by the next cycle's CPU access); IRQs only for the first
    /// collision after the register was cleared.
    #[cold]
    fn collide(&mut self, ss: [u8; 2], sb: [u8; 2]) {
        // Collisions a read in this or the previous cycle still clears.
        let now = self.cycle_stamp();
        let keep = |(read, next): (u32, u32), c: [u8; 2]| {
            if now == read {
                0
            } else if now == next {
                c[1]
            } else {
                c[0] | c[1]
            }
        };
        let ss = keep(self.coll_clr[0], ss);
        let sb = keep(self.coll_clr[1], sb);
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
            // A new pair is latched at every pixel with phase false; the last one
            // of the run stays.
            let o = self.mc_phase as usize;
            if n > o {
                let k = o + ((n - 1 - o) & !1);
                self.mc_pair = (((self.shifter as u32) << k) >> 6) as u8 & 3;
            }
        }
        self.shifter = ((self.shifter as u32) << n) as u8;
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

impl crate::state::Field for GData {
    fn field(&mut self, s: &mut crate::state::Snap) {
        self.0.field(s);
    }
}

impl crate::state::Field for Vic {
    fn field(&mut self, s: &mut crate::state::Snap) {
        let Vic {
            model,
            t,
            regs,
            line,
            cycle,
            raster_y,
            raster_compare,
            irq_latch,
            raster_match,
            vc,
            vcbase,
            rc,
            vmli,
            display_state,
            den_latch,
            bad_line,
            vmatrix,
            ba_low,
            ba_cycles,
            refresh,
            sprite_ptr,
            sp_dma,
            sp_display,
            sp_exp,
            sp_crunched,
            sp_armed,
            sp_new,
            sp_gone,
            sp_shifting,
            sp_x,
            sp_pri,
            sp_mcm,
            sp_xexp,
            sp_reg_pend,
            sp_mcbase,
            sp_mc,
            sp_data,
            sp_shift,
            sp_pos,
            sp_xff,
            sp_pairs,
            coll_ss,
            coll_sb,
            coll_clr,
            gfetch,
            glatch,
            shifter,
            shift_c,
            mc_phase,
            mc_pair,
            gmode,
            g_ctrl,
            main_border,
            vert_border,
            gfx_blank,
            col_a,
            col_b,
            xscroll,
            xs_pend,
            col_split,
            col_written,
            lp_low,
            lp_triggered,
            lpx,
            lpy,
            pen_cycle,
            pen_draw_line,
            pen_col,
            pen_line,
            pen_min_luma,
            pen_off,
            pen_hold,
            pend_from,
            pend_to,
            pend_line,
            pend_g,
            dirty,
            no_defer,
            phi1_data,
            frame,
            fb,
            last_frame,
            layers,
        } = self;
        model.field(s);
        // The geometry follows the model; the framebuffers are saved as raw bytes of
        // the model's size.
        if s.loading() {
            *t = model.timing();
            if fb.len() != t.fb_len() {
                *fb = vec![0; t.fb_len()].into_boxed_slice();
                *last_frame = vec![0; t.fb_len()].into_boxed_slice();
            }
            // Not saved: a layer map asked for keeps running in the new geometry.
            if let Some(l) = layers
                && l.cur.len() != t.fb_len()
            {
                l.cur = vec![layer::BORDER; t.fb_len()].into_boxed_slice();
                l.last = vec![layer::BORDER; t.fb_len()].into_boxed_slice();
            }
        }
        regs.field(s);
        line.field(s);
        cycle.field(s);
        raster_y.field(s);
        raster_compare.field(s);
        irq_latch.field(s);
        raster_match.field(s);
        vc.field(s);
        vcbase.field(s);
        rc.field(s);
        vmli.field(s);
        display_state.field(s);
        den_latch.field(s);
        bad_line.field(s);
        vmatrix.field(s);
        ba_low.field(s);
        ba_cycles.field(s);
        refresh.field(s);
        sprite_ptr.field(s);
        sp_dma.field(s);
        sp_display.field(s);
        sp_exp.field(s);
        sp_crunched.field(s);
        sp_armed.field(s);
        sp_new.field(s);
        sp_gone.field(s);
        sp_shifting.field(s);
        sp_x.field(s);
        sp_pri.field(s);
        sp_mcm.field(s);
        sp_xexp.field(s);
        sp_reg_pend.field(s);
        sp_mcbase.field(s);
        sp_mc.field(s);
        sp_data.field(s);
        sp_shift.field(s);
        sp_pos.field(s);
        sp_xff.field(s);
        sp_pairs.field(s);
        coll_ss.field(s);
        coll_sb.field(s);
        coll_clr.field(s);
        gfetch.field(s);
        glatch.field(s);
        shifter.field(s);
        shift_c.field(s);
        mc_phase.field(s);
        mc_pair.field(s);
        gmode.field(s);
        g_ctrl.field(s);
        main_border.field(s);
        vert_border.field(s);
        gfx_blank.field(s);
        col_a.field(s);
        col_b.field(s);
        xscroll.field(s);
        xs_pend.field(s);
        col_split.field(s);
        col_written.field(s);
        lp_low.field(s);
        lp_triggered.field(s);
        lpx.field(s);
        lpy.field(s);
        pen_cycle.field(s);
        pen_draw_line.field(s);
        pen_col.field(s);
        pen_line.field(s);
        pen_min_luma.field(s);
        pen_off.field(s);
        pen_hold.field(s);
        pend_from.field(s);
        pend_to.field(s);
        pend_line.field(s);
        pend_g.field(s);
        dirty.field(s);
        no_defer.field(s);
        phi1_data.field(s);
        frame.field(s);
        s.bytes(fb);
        s.bytes(last_frame);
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
                rom_sel: 0x1000,
                rom_banks: 0x4000,
                open: None,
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

    /// Run like `C64::tick`: CIA1 PB4 held high, light pen device as set.
    fn run_pen(v: &mut Vic, m: &Mem, cycles: usize) {
        for _ in 0..cycles {
            v.phi1(&m.view());
            v.set_lightpen(false);
            v.phi2(&m.view());
        }
    }

    #[test]
    fn pen_device_latches_its_position() {
        let m = Mem::new();
        let mut v = Vic::new();
        to(&mut v, &m, 90, 1);
        // Column 502 is drawn in cycle 1 of the next line; still latches its own line.
        v.set_pen(Some((502, 100, 0)));
        while !(v.line == 101 && v.cycle == 1) {
            run_pen(&mut v, &m, 1);
            assert_eq!(v.peek(0x19) & 0x08, 0, "line {} cycle {}", v.line, v.cycle);
        }
        run_pen(&mut v, &m, 1);
        assert_eq!(
            (v.peek(0x13), v.peek(0x14)),
            (((0x194 + 502) % 504 / 2) as u8, 100)
        );
        assert!(v.lp_low, "pulse holds the line low");
        run_pen(&mut v, &m, PEN_PULSE as usize);
        assert!(v.lp_low);
        run_pen(&mut v, &m, 1);
        assert!(!v.lp_low, "pulse over");
        // Gate: black pixels never fire.
        v.set_pen(Some((0, 200, 1)));
        to(&mut v, &m, 10, 1);
        v.set_pen(Some((0, 200, 1)));
        run_pen(&mut v, &m, 63 * 200);
        assert_eq!(v.peek(0x14), 100);
        v.set_pen(Some((0, 200, 0)));
        run_pen(&mut v, &m, 63 * 312);
        assert_eq!((v.peek(0x13), v.peek(0x14)), ((0x194 / 2) as u8, 200));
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
    fn lightpen_blocked_in_last_line_and_rearmed_in_line_0() {
        let m = Mem::new();
        let mut v = Vic::new();
        // Edge in cycle 63 of line 310 latches line 311's first position.
        to(&mut v, &m, 310, 63);
        v.phi1(&m.view());
        v.set_lightpen(true);
        v.phi2(&m.view());
        assert_eq!((v.peek(0x13), v.peek(0x14)), (0xCA, 0x37));
        v.set_lightpen(false);
        // Next frame: an edge in line 311, cycle 2 is ignored; the input still low at
        // the re-arm in line 0 latches there.
        to(&mut v, &m, 311, 2);
        v.phi1(&m.view());
        v.set_lightpen(true);
        v.phi2(&m.view());
        assert_eq!((v.peek(0x13), v.peek(0x14)), (0xCA, 0x37));
        to(&mut v, &m, 0, 2);
        assert_eq!((v.peek(0x13), v.peek(0x14)), (0xD1, 0x00));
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
        v.flush();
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
    fn ntsc_frame_is_65_by_263() {
        let m = Mem::new();
        let mut v = Vic::new();
        v.set_model(VicModel::Mos6567R8);
        assert_eq!(v.fb.len(), 520 * 263);
        run(&mut v, &m, 65 * 263);
        assert_eq!((v.line, v.cycle, v.frame), (0, 1, 1));
        // Back to PAL: geometry and buffers follow.
        v.set_model(VicModel::Mos6569);
        assert_eq!(v.fb.len(), FB_WIDTH * FB_HEIGHT);
        run(&mut v, &m, 63 * 312);
        assert_eq!(v.frame, 2);
    }

    /// phi1timing_ntsc (real 6567R8): p-accesses of sprites 0-3 in cycles 59, 61, 63,
    /// 65, sprites 4-7 in 2, 4, 6, 8; BA three cycles ahead.
    #[test]
    fn ntsc_sprite_slots() {
        let t = &NTSC;
        let p: Vec<usize> = (0..8)
            .map(|n| (1..=65).find(|&c| t.sprite_slot[c] == n as u8).unwrap())
            .collect();
        assert_eq!(p, [59, 61, 63, 65, 2, 4, 6, 8]);
        assert_eq!(t.sprite_slot[1], 3 | 8);
        assert_eq!(t.sprite_ba[56] & 1, 1);
        assert_eq!(t.sprite_ba[55] & 1, 0);
        // PAL stays as before.
        let p: Vec<usize> = (0..8)
            .map(|n| (1..=63).find(|&c| PAL.sprite_slot[c] == n as u8).unwrap())
            .collect();
        assert_eq!(p, [58, 60, 62, 1, 3, 5, 7, 9]);
    }

    /// 6567R56A: 64 × 262, sprite slots as on the R8 (phi1timing_ntscold), no
    /// repeated X window; DMA checks three cycles before sprite 0's p-access.
    #[test]
    fn ntsc_old_geometry() {
        let m = Mem::new();
        let mut v = Vic::new();
        v.set_model(VicModel::Mos6567R56A);
        assert_eq!(v.fb.len(), 512 * 262);
        run(&mut v, &m, 64 * 262);
        assert_eq!((v.line, v.cycle, v.frame), (0, 1, 1));
        let t = &NTSC_OLD;
        let p: Vec<usize> = (0..8)
            .map(|n| (1..=64).find(|&c| t.sprite_slot[c] == n as u8).unwrap())
            .collect();
        assert_eq!(p, [59, 61, 63, 1, 3, 5, 7, 9]);
        for c in 2..=64 {
            assert_eq!(t.window_x[c], (t.window_x[c - 1] + 8) % 0x200, "cycle {c}");
        }
        assert_eq!([PAL.sp_check, NTSC.sp_check, t.sp_check], [55, 56, 56]);
        // The 8562 is an R8 with the HMOS extras.
        assert!(std::ptr::eq(VicModel::Mos8562.timing(), &NTSC));
        assert!(VicModel::Mos8562.is_hmos() && !VicModel::Mos6567R56A.is_hmos());
    }

    /// spriteenable1/2_ntsc(old): the DMA checks run in cycles 56/57 on NTSC – MxE set
    /// in cycle 56 starts DMA in 57, too late for the first s-access ($FF).
    #[test]
    fn ntsc_late_sprite_dma_reads_ff_in_first_s_access() {
        for model in [VicModel::Mos6567R8, VicModel::Mos6567R56A] {
            let (mut v, m) = sprite_setup(0x00);
            v.set_model(model);
            v.write(0x15, 0x00);
            run(&mut v, &m, 65 * 263);
            to(&mut v, &m, 60, 56);
            cycle_with_write(&mut v, &m, 0x15, 0x01);
            to(&mut v, &m, 0, 1);
            to(&mut v, &m, 1, 1);
            assert_eq!(extent(&v, 1), Some(((61, 61), (100, 107))), "{model:?}");
        }
    }

    #[test]
    fn x_columns_round_trip() {
        for t in [&PAL, &NTSC, &NTSC_OLD] {
            for x in (0..t.x_wrap).step_by(7) {
                assert_eq!(t.x_of_col(t.column_of_x(x)), x, "x {x:#x}");
            }
            assert_eq!(t.x_at(1, 0), if t.cycles == 63 { 0x194 } else { 0x19C });
        }
        assert_eq!(PAL.column_of_x(0x194), 0);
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
    fn late_bad_line_g_access_still_idle() {
        let m = Mem::new();
        let mut v = Vic::new();
        v.write(0x11, 0x1B); // YSCROLL=3: line $32 is no bad line, VIC idle
        to(&mut v, &m, 0x32, 16);
        assert!(!v.display_state);
        cycle_with_write(&mut v, &m, 0x11, 0x1A); // bad line from cycle 17
        v.phi1(&m.view());
        assert!(v.bad_line && v.display_state);
        assert_eq!((v.vmli, v.vc), (0, 0), "g-access of cycle 17 is idle");
        v.phi2(&m.view()); // c-access writes index 0
        v.phi1(&m.view());
        assert_eq!((v.vmli, v.vc), (1, 1), "display g-access from cycle 18");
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
        let t = v.t;
        for y in 0..t.lines as usize {
            for x in 0..t.x_wrap {
                if v.last_frame[y * t.fb_width + t.column_of_x(x)] == c {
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

    /// Deferred windows (line batching) render exactly like windows drawn directly,
    /// under random register writes at random cycles and random memory.
    #[test]
    fn deferred_windows_match_direct_drawing() {
        // The 8565's mode switches reach into the next window (`GMODE_CARRY`).
        for model in [VicModel::Mos6569, VicModel::Mos8565] {
            deferred_windows_match_direct_drawing_on(model);
        }
    }

    fn deferred_windows_match_direct_drawing_on(model: VicModel) {
        let mut m = Mem::new();
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for b in m.ram.iter_mut() {
            *b = rnd() as u8;
        }
        for b in m.chargen.iter_mut() {
            *b = rnd() as u8;
        }
        for b in m.color.iter_mut() {
            *b = rnd() as u8;
        }
        let mut a = Vic::new();
        let mut b = Vic::new();
        b.no_defer = true;
        // The layer map (#133) must not change a pixel either.
        let mut c = Vic::new();
        c.set_layers(true);
        for v in [&mut a, &mut b, &mut c] {
            v.model = model;
            v.write(0x11, 0x1B);
            v.write(0x16, 0x08);
            v.write(0x18, 0x14);
        }
        // Phases: quiet stretches (long deferred runs) alternating with write bursts.
        for frame in 0..40u32 {
            let density = [0u64, 2000, 200, 20][(frame % 4) as usize];
            let regs: &[u8] = if frame % 8 < 4 {
                &[0x11, 0x16, 0x20, 0x21, 0x22, 0x23, 0x24]
            } else {
                &[
                    0x00, 0x01, 0x10, 0x11, 0x15, 0x16, 0x17, 0x1B, 0x1C, 0x1D, 0x20, 0x21, 0x27,
                ]
            };
            for _ in 0..63 * 312 {
                a.phi1(&m.view());
                b.phi1(&m.view());
                c.phi1(&m.view());
                if density != 0 && rnd() % density == 0 {
                    let r = regs[(rnd() % regs.len() as u64) as usize];
                    let mut val = rnd() as u8;
                    if r == 0x11 {
                        // Keep bit 7 clear (raster compare) and mostly keep DEN.
                        val = (val & 0x7F) | if rnd() % 4 != 0 { 0x10 } else { 0 };
                    }
                    a.write(r, val);
                    b.write(r, val);
                    c.write(r, val);
                }
                a.phi2(&m.view());
                b.phi2(&m.view());
                c.phi2(&m.view());
                if rnd() % 5000 == 0 {
                    a.flush();
                    assert!(
                        a.fb[..] == b.fb[..],
                        "{model:?} frame {frame} line {} cycle {}",
                        a.line,
                        a.cycle
                    );
                }
            }
            assert!(a.last_frame[..] == b.last_frame[..], "frame {frame}");
            assert!(
                a.last_frame[..] == c.last_frame[..],
                "layers, frame {frame}"
            );
        }
    }

    #[test]
    fn layer_map_names_the_sources() {
        let (mut v, mut m) = sprite_setup(0xFF);
        // Every character: left half foreground.
        m.chargen.fill(0xF0);
        v.set_layers(true);
        assert!(v.last_layers().is_some());
        run(&mut v, &m, 63 * 312 * 3);
        let t = v.t;
        let at =
            |v: &Vic, x: u16, y: usize| v.last_layers().unwrap()[y * t.fb_width + t.column_of_x(x)];
        assert_eq!(at(&v, 24, 0x40), layer::FOREGROUND);
        assert_eq!(at(&v, 27, 0x40), layer::FOREGROUND);
        assert_eq!(at(&v, 28, 0x40), layer::BACKGROUND);
        assert_eq!(at(&v, 110, 70), layer::SPRITE);
        assert_eq!(at(&v, 10, 0x40), layer::BORDER, "left border");
        assert_eq!(at(&v, 100, 0x20), layer::BORDER, "top border");
        // Sprite 0 behind the foreground, sprite 3 in front, overlapping: only the
        // topmost (lowest-numbered) sprite's priority counts, so on character pixels
        // the foreground hides both.
        v.write(0x1B, 0x01);
        v.write(0x00, 24);
        v.write(0x06, 40);
        v.write(0x07, 60);
        m.ram[0x07FB] = 13;
        v.write(0x15, 0x09);
        run(&mut v, &m, 63 * 312 * 2);
        assert_eq!(at(&v, 24, 70), layer::FOREGROUND);
        assert_eq!(at(&v, 28, 70), layer::SPRITE);
        assert_eq!(at(&v, 40, 70), layer::FOREGROUND, "sprite 0 on top, behind");
        assert_eq!(at(&v, 44, 70), layer::SPRITE, "sprite 0 wins over 3");
        assert_eq!(at(&v, 50, 70), layer::SPRITE + 3);
        v.set_layers(false);
        assert!(v.last_layers().is_none());
    }

    #[test]
    fn sprite_x_expansion_cleared_mid_sprite() {
        let (mut v, m) = sprite_setup(0xFF);
        v.write(0x1D, 0x01);
        run(&mut v, &m, 63 * 312 * 2);
        // Clear MxXE in the cycle whose window starts at X = 112: from X = 118 on
        // (bit 9, first half) every pixel shifts, so bits 9..23 cover X = 118..132.
        let c = (1..=63u8)
            .find(|&c| PAL.window_x[c as usize] == 112)
            .unwrap();
        to(&mut v, &m, 70, c);
        cycle_with_write(&mut v, &m, 0x1D, 0x00);
        to(&mut v, &m, 71, 1);
        v.flush();
        let row = &v.fb[70 * FB_WIDTH..];
        let lit: Vec<u16> = (90..160u16).filter(|&x| row[column_of_x(x)] == 1).collect();
        assert_eq!(lit, (100..=132).collect::<Vec<_>>());
    }

    #[test]
    fn sprite_holds_pixel_while_its_shift_register_loads() {
        // Sprite 0 at X = 332 ends at 355, inside its own s-access window (354..361):
        // it holds pixel 22 (set in $02) and hits sprite 1's pixel 23 ($55).
        let (mut v, mut m) = sprite_setup(0x02);
        m.ram[0x07F9] = 14;
        m.ram[0x0380..0x0380 + 63].fill(0x55);
        for (reg, value) in [
            (0x00, 0x4C),
            (0x02, 0x4C),
            (0x03, 60),
            (0x10, 0x03),
            (0x15, 0x03),
        ] {
            v.write(reg, value);
        }
        run(&mut v, &m, 63 * 312 * 2);
        assert_eq!(v.read(0x1E), 0x03);
        // Not at X = 330: sprite 0 has run out before the window.
        v.write(0x00, 0x4A);
        v.write(0x02, 0x4A);
        run(&mut v, &m, 63 * 312 * 2);
        v.read(0x1E);
        run(&mut v, &m, 63 * 312);
        assert_eq!(v.read(0x1E), 0x00);
    }

    #[test]
    fn sprite_enable_cleared_before_display_check() {
        // MxE cleared in cycle 57 after the DMA check: DMA runs, display stays off.
        let (mut v, m) = sprite_setup(0xFF);
        v.write(0x15, 0x00);
        run(&mut v, &m, 63 * 312);
        v.write(0x15, 0x01);
        to(&mut v, &m, 60, 57);
        cycle_with_write(&mut v, &m, 0x15, 0x00);
        assert_eq!(v.sp_dma, 0x01);
        to(&mut v, &m, 0, 1);
        to(&mut v, &m, 1, 1);
        assert_eq!(extent(&v, 1), None);
    }

    #[test]
    fn late_sprite_dma_reads_ff_in_first_s_access() {
        // MxE set in cycle 55 (after that cycle's check): DMA starts in cycle 56, BA
        // is low for only 2 cycles before the first s-access, which reads $FF.
        let (mut v, m) = sprite_setup(0x00);
        v.write(0x15, 0x00);
        run(&mut v, &m, 63 * 312);
        to(&mut v, &m, 60, 55);
        cycle_with_write(&mut v, &m, 0x15, 0x01);
        to(&mut v, &m, 0, 1);
        to(&mut v, &m, 1, 1);
        // Only the first byte of the first row: 8 pixels at X = 100..107.
        assert_eq!(extent(&v, 1), Some(((61, 61), (100, 107))));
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

    /// First X coordinate of color `c` in line `y` of the last frame.
    fn first_x(v: &Vic, y: usize, c: u8) -> Option<u16> {
        (0..0x1F8u16).find(|&x| v.last_frame[y * FB_WIDTH + column_of_x(x)] == c)
    }

    #[test]
    fn sprite_x_write_acts_from_pixel_4_of_its_cycle() {
        // spritex/testsuite: a write in cycle 25 lands between the compares at 95 and 96.
        for (old, new, start) in [(95, 96, 95), (97, 96, 96), (95, 94, 95)] {
            let (mut v, m) = sprite_setup(0xFF);
            v.write(0x00, old);
            run(&mut v, &m, 63 * 312 * 2);
            to(&mut v, &m, 70, 25);
            cycle_with_write(&mut v, &m, 0x00, new);
            to(&mut v, &m, 0, 2);
            assert_eq!(first_x(&v, 70, 1), Some(start), "{old} -> {new}");
            assert_eq!(first_x(&v, 71, 1), Some(new as u16));
        }
    }

    #[test]
    fn color_write_shows_from_second_window_pixel() {
        let m = Mem::new();
        let mut v = Vic::new();
        v.write(0x20, 2);
        to(&mut v, &m, 20, 30);
        cycle_with_write(&mut v, &m, 0x20, 7);
        to(&mut v, &m, 0, 2);
        let row = &v.last_frame[20 * FB_WIDTH..21 * FB_WIDTH];
        // Cycle 30's window starts at column 29 * 8 - 4 = 228; pixel 0 keeps the old color.
        assert!(row[..229].iter().all(|&p| p == 2));
        assert!(row[229..].iter().all(|&p| p == 7));
    }

    #[test]
    fn mos8565_grey_dot_on_every_color_write() {
        let m = Mem::new();
        let mut v = Vic::new();
        v.model = VicModel::Mos8565;
        v.write(0x20, 2);
        to(&mut v, &m, 20, 30);
        cycle_with_write(&mut v, &m, 0x20, 7);
        to(&mut v, &m, 20, 40);
        // The same value again still shows the dot.
        cycle_with_write(&mut v, &m, 0x20, 7);
        to(&mut v, &m, 0, 2);
        let row = &v.last_frame[20 * FB_WIDTH..21 * FB_WIDTH];
        // Windows of cycles 30 and 40 start at columns 228 and 308.
        assert!(row[..228].iter().all(|&p| p == 2));
        assert_eq!((row[228], row[308]), (0x0F, 0x0F));
        assert!(row[229..308].iter().chain(&row[309..]).all(|&p| p == 7));
    }

    #[test]
    fn ecm_switch_acts_later_on_the_8565() {
        // Multicolor text; ECM set in cycle 30 makes it an invalid mode (black): from
        // pixel 4 of the write window on the 6569, from the next window on the 8565;
        // clearing it again in cycle 40 ends the black at pixel 6 / pixel 9, where the
        // 8565 shows a foreground pixel one pixel early when the shifter loads there
        // (modesplit, videomode `-8565` references).
        let cases = [
            // (model, char byte, its color, ECM on, ECM off)
            (VicModel::Mos6569, 0xFF, 7, 4, 6),
            (VicModel::Mos6569, 0x55, 2, 4, 6),
            (VicModel::Mos8565, 0xFF, 7, 8, 8),
            (VicModel::Mos8565, 0x55, 2, 8, 9),
        ];
        for (model, byte, color, on, off) in cases {
            let mut m = Mem::new();
            m.ram.fill(byte);
            m.chargen.fill(byte);
            m.color.fill(0x0F);
            let mut v = Vic::new();
            v.model = model;
            v.write(0x11, 0x1B);
            v.write(0x16, 0x18);
            v.write(0x18, 0x14);
            v.write(0x21, 6);
            v.write(0x22, 2);
            run(&mut v, &m, 63 * 312 * 2);
            to(&mut v, &m, 100, 30);
            cycle_with_write(&mut v, &m, 0x11, 0x5B);
            to(&mut v, &m, 100, 40);
            cycle_with_write(&mut v, &m, 0x11, 0x1B);
            to(&mut v, &m, 0, 2);
            let row = &v.last_frame[100 * FB_WIDTH..101 * FB_WIDTH];
            // Windows of cycles 30 and 40 start at columns 228 and 308.
            let (a, b) = (228 + on, 308 + off);
            let case = format!("{model:?} {byte:02x}");
            assert!(row[200..a].iter().all(|&p| p == color), "{case}");
            assert!(row[a..b].iter().all(|&p| p == 0), "{case}");
            assert!(row[b..340].iter().all(|&p| p == color), "{case}");
        }
    }

    #[test]
    fn early_8565_shows_the_new_color_from_pixel_0() {
        for (model, first) in [(VicModel::Mos6569, 2), (VicModel::Mos8565Early, 7)] {
            let m = Mem::new();
            let mut v = Vic::new();
            v.model = model;
            v.write(0x20, 2);
            to(&mut v, &m, 20, 30);
            cycle_with_write(&mut v, &m, 0x20, 7);
            to(&mut v, &m, 0, 2);
            let row = &v.last_frame[20 * FB_WIDTH..21 * FB_WIDTH];
            // Cycle 30's window starts at column 228: no grey dot on either chip.
            assert!(row[..228].iter().all(|&p| p == 2));
            assert_eq!(row[228], first, "{model:?}");
            assert!(row[229..].iter().all(|&p| p == 7));
        }
    }

    #[test]
    fn bmm_acts_from_pixel_4_when_set_and_pixel_6_when_cleared() {
        let mut m = Mem::new();
        m.ram[0x0400..0x07E8].fill(0x45); // bitmap colors 4 (bits 1) / 5 (bits 0)
        let mut v = Vic::new();
        v.write(0x11, 0x1B);
        v.write(0x16, 0x08);
        v.write(0x18, 0x14); // VM $0400, chargen $1000, bitmap $0000 (all zero)
        v.write(0x21, 6);
        run(&mut v, &m, 63 * 312);
        to(&mut v, &m, 0x34, 30);
        cycle_with_write(&mut v, &m, 0x11, 0x3B);
        to(&mut v, &m, 0x34, 40);
        cycle_with_write(&mut v, &m, 0x11, 0x1B);
        to(&mut v, &m, 0, 2);
        let row = &v.last_frame[0x34 * FB_WIDTH..0x35 * FB_WIDTH];
        // Cycle 30's window starts at column 228, cycle 40's at 308.
        assert!(row[200..232].iter().all(|&p| p == 6));
        assert!(row[232..314].iter().all(|&p| p == 5));
        assert!(row[314..340].iter().all(|&p| p == 6));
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

    /// Lines in which sprite 3 starts shifting (checked after cycle 59's window).
    fn sprite3_lines(x: u8) -> Vec<u16> {
        let (mut v, m) = sprite_setup(0xFF);
        v.write(0x15, 0x08);
        v.write(0x06, x);
        v.write(0x07, 60);
        v.write(0x10, 0x08);
        let mut lines = Vec::new();
        for line in 50..90 {
            to(&mut v, &m, line, 60);
            if v.sp_shifting & 0x08 != 0 {
                lines.push(line);
            }
            v.sp_shifting = 0;
        }
        lines
    }

    #[test]
    fn sprite_at_x_164_starts_in_its_y_line() {
        // X >= $164 matches after the display switch in cycle 58: the sprite starts in
        // line Y with stale buffer data, and the row fetched in the line after DMA end
        // is dropped with the display in cycle 58 (sbsprf24-164).
        assert_eq!(sprite3_lines(0x63), (61..82).collect::<Vec<_>>());
        assert_eq!(sprite3_lines(0x64), (60..81).collect::<Vec<_>>());
    }

    /// Last sprite X (sprite `n` at X, sprite `m` at X + 1, only row 20 set so they
    /// overlap in the line after DMA end) that still collides.
    fn last_colliding_x(n: usize, m: usize) -> u16 {
        let mut mem = Mem::new();
        mem.ram[0x07F8 + n] = 13;
        mem.ram[0x07F8 + m] = 14;
        mem.ram[0x0340 + 60] = 0x40;
        mem.ram[0x0380 + 60] = 0x80;
        let mut v = Vic::new();
        v.write(0x11, 0x1B);
        v.write(0x18, 0x14);
        for k in 0..8 {
            v.write(2 * k + 1, 0x80);
        }
        v.write(0x15, 1 << n | 1 << m);
        let mut last = 0;
        for x in 0x158u16..0x168 {
            to(&mut v, &mem, 0xA2, 20);
            v.write(2 * n as u8, x as u8);
            v.write(2 * m as u8, (x + 1) as u8);
            v.write(0x10, ((x >> 8) as u8) << n | (((x + 1) >> 8) as u8) << m);
            to(&mut v, &mem, 0x90, 1);
            v.read(0x1E);
            to(&mut v, &mem, 0xA0, 1);
            if v.read(0x1E) != 0 {
                last = x;
            }
        }
        last
    }

    #[test]
    fn collision_read_also_clears_the_next_12_pixels() {
        // Two identical one-pixel sprites at the same X: reads in cycles 30 and 40 of
        // every line. Collisions are seen by one of the reads, except for the 12
        // pixels after the clearing read's sample point (spritevssprite).
        let mut mem = Mem::new();
        mem.ram[0x07F8] = 13;
        mem.ram[0x07F9] = 13;
        mem.ram[0x0340 + 30] = 0x80;
        let (x0, x1) = (PAL.window_x[30] - 8, PAL.window_x[40] - 8);
        let mut lost = Vec::new();
        for x in x0..x1 {
            let mut v = Vic::new();
            v.write(0x11, 0x1B);
            v.write(0x18, 0x14);
            for n in 0..2 {
                v.write(2 * n, x as u8);
                v.write(2 * n + 1, 0x80);
            }
            v.write(0x10, if x > 0xFF { 0x03 } else { 0 });
            v.write(0x15, 0x03);
            let mut seen = false;
            for line in 0x80..0x9F {
                for c in [30, 40] {
                    to(&mut v, &mem, line, c);
                    v.phi1(&mem.view());
                    seen |= v.read(0x1E) != 0;
                    v.phi2(&mem.view());
                }
            }
            if !seen {
                lost.push(x);
            }
        }
        assert_eq!(lost.len(), 12, "{lost:x?}");
        assert!(lost.windows(2).all(|w| w[1] == w[0] + 1), "{lost:x?}");
    }

    #[test]
    fn sprite_display_ends_in_cycle_58() {
        // spritegap3 (6569): the row fetched in the line after DMA end still starts
        // before X(58, 0) = $164 (collision pixel X + 1), sprite 0 (p-access in cycle
        // 58) only up to X = $161.
        assert_eq!(last_colliding_x(0, 1), 0x161);
        assert_eq!(last_colliding_x(0, 5), 0x161);
        assert_eq!(last_colliding_x(1, 2), 0x162);
        assert_eq!(last_colliding_x(4, 7), 0x162);
    }
}
