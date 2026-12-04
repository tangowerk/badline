//! VICE testprogs runner (SPEC "Decisions (M5)").
//!
//! Reads `testbench/c64-testlist.in` from a testprogs checkout (`cargo xtask fetch` →
//! `testdata/testprogs`), runs every supported entry on a freshly booted C64 (clone of
//! one boot) and judges it like the VICE testbench: tests report through the debug
//! cartridge register $D7FF ($00 pass, $FF fail); screenshot tests are compared with
//! `references/<prg>.png` at colour-index level (the references use the Pepto palette).
//!
//! Format of a test list line: `<dir>,<prg>,<type>,<timeout cycles>,<options…>`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use badline_core::c64::C64;
use badline_core::c64::cia::CiaModel;
use badline_core::c64::sid::SidModel;
use badline_core::c64::vic::VicModel;
use badline_core::c64::vic::{NTSC, VISIBLE_H, VISIBLE_W};

/// Test list inside a testprogs checkout.
pub const TESTLIST: &str = "testbench/c64-testlist.in";

/// Top-level directories in scope; everything else is reported as unsupported.
const SCOPE: &[&str] = &[
    "VICII/",
    "CPU/",
    "CIA/",
    "interrupts/",
    "general/",
    "C64/",
    "SID/",
    "drive/",
    "vdrive/",
    "testbench/selftest/",
];

/// Cartridge images of types badline does not emulate yet, by file-name prefix
/// (freezers and Pagefox, backlog #135).
const CART_UNSUPPORTED: &[(&str, &str)] = &[
    ("ar", "Action Replay (freezer, #135)"),
    ("np", "Nordic/Atomic Power (freezer, #135)"),
    ("writeram-", "Pagefox (#135)"),
    ("godot", "Pagefox (#135)"),
    ("mmcr", "MMC Replay (#135)"),
];

/// Pepto's PAL palette as used by VICE for the reference screenshots (`pepto-pal.vpl`).
pub const PEPTO: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00],
    [0xFF, 0xFF, 0xFF],
    [0x68, 0x37, 0x2B],
    [0x70, 0xA4, 0xB2],
    [0x6F, 0x3D, 0x86],
    [0x58, 0x8D, 0x43],
    [0x35, 0x28, 0x79],
    [0xB8, 0xC7, 0x6F],
    [0x6F, 0x4F, 0x25],
    [0x43, 0x39, 0x00],
    [0x9A, 0x67, 0x59],
    [0x44, 0x44, 0x44],
    [0x6C, 0x6C, 0x6C],
    [0x9A, 0xD2, 0x84],
    [0x6C, 0x5E, 0xB5],
    [0x95, 0x95, 0x95],
];

/// Lorenz tests whose outcome depends on the CIA1 timer phase at RUN (a race inside
/// the test, real machines fail them now and then too). trap16/17 put the
/// instruction under test on $FFFE/$FFFF (the IRQ vector, all-RAM). The iteration
/// whose operand bytes form `SEI` leaves I set while the test re-enables the KERNAL
/// timer IRQ, so a timer underflow in that window keeps /IRQ asserted; the next `PLP`
/// (I clear) then vectors through the test bytes. Measured over 24 start phases: 18
/// pass. These get retried with shifted start phases.
const PHASE_SENSITIVE: &[&str] = &[
    "trap16ane.prg",
    "trap16lxa.prg",
    "trap17ane.prg",
    "trap17lxa.prg",
];
/// emu-fuxxor tests that talk to a real drive (readme: "fails without true drive
/// emulation") – a C64 with a 1541 attached, as in the original setting.
const FUXXOR_DRIVE: &[&str] = &["ef2-inst1.prg", "test-fuxxored.prg"];
/// TOD tests that depend on the beat between the 50 Hz mains and the 50.12 Hz frame
/// rate (testlist: "not 100% stable - rerun on failure"); retried with the mains
/// phase shifted by [`MAINS_SHIFTS`] cycles.
const MAINS_SENSITIVE: &[&str] = &["hzsync6.prg"];
/// Mains phase shifts in cycles (quarters of the 19 705-cycle mains period).
const MAINS_SHIFTS: &[u64] = &[0, 4_926, 9_852, 14_778];
/// Start-phase shifts (cycles before RUN) tried for [`PHASE_SENSITIVE`] tests.
const PHASE_SHIFTS: &[u64] = &[0, 9_973, 19_391, 31_337];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Exitcode,
    Screenshot,
    Interactive,
    Analyzer,
}

/// What the test list expects (`expect:error`, `expect:timeout`; default: pass).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expect {
    Pass,
    Error,
    Timeout,
}

#[derive(Clone, Debug)]
pub struct Entry {
    /// Directory relative to the testprogs root, e.g. `VICII/spritecrunch`.
    pub dir: String,
    pub prg: String,
    pub kind: Kind,
    /// Emulated cycles from power-on before the test counts as timed out.
    pub timeout: u64,
    pub options: Vec<String>,
    pub expect: Expect,
    /// Unique name: `<dir>/<prg>`, plus `:screenshot` and machine options if needed.
    pub id: String,
    /// Screenshot entry whose reference does not exist upstream (`fetch` left a
    /// `.missing` marker) – set by [`load_list`].
    pub no_reference: bool,
    /// For such an entry: an x64sc screenshot (`cargo xtask vice-suite --make-refs`)
    /// stands in as the reference (`<prg>.png.x64sc`, local).
    pub x64sc_reference: bool,
    /// Chip for PAL entries that don't ask for the 6569 (`vicii-old`): set by
    /// [`set_vic_override`] (`testprogs --vic`, like the testbench's video subtype).
    pub vic_override: Option<VicModel>,
}

impl Entry {
    fn has(&self, opt: &str) -> bool {
        self.options.iter().any(|o| o == opt)
    }

    /// Why badline can't run this entry yet (`None` = runnable).
    pub fn unsupported(&self) -> Option<String> {
        match self.kind {
            Kind::Interactive if self.dir.starts_with("drive/") => {
                return Some(
                    "interactive, scripted in badline-core tests/drive_interactive.rs".into(),
                );
            }
            Kind::Interactive => return Some("interactive".into()),
            Kind::Analyzer => return Some("analyzer".into()),
            _ => {}
        }
        if self.no_reference && !self.x64sc_reference {
            return Some(
                "no reference screenshot upstream (cargo xtask vice-suite --make-refs)".into(),
            );
        }
        if !SCOPE
            .iter()
            .any(|s| format!("{}/", self.dir).starts_with(s))
        {
            return Some("out of scope".into());
        }
        if let Some(crt) = self.cart_image() {
            if let Some((_, why)) = CART_UNSUPPORTED.iter().find(|(p, _)| crt.starts_with(p)) {
                return Some(why.to_string());
            }
        } else if self.prg.is_empty() {
            return Some("no program".into());
        }
        for o in &self.options {
            let (key, _) = o.split_once(':').unwrap_or((o, ""));
            match key {
                "cia-old" | "cia-new" | "vicii-pal" | "vicii-old" | "vicii-new" | "sid-old"
                | "sid-new" | "comment" | "warn" | "expect" | "vicii-ntsc" | "vicii-ntscold" => {}
                "vicii-drean" => return Some("Drean (PAL-N)".into()),
                // Entries with an image get a true drive (vdrive under `vdrive/`).
                "mountd64" | "mountg64" | "mountp64" | "mountcrt" => {}
                k if k.starts_with("mount") => return Some("disk/cartridge image".into()),
                k => return Some(format!("option {k}")),
            }
        }
        None
    }

    /// Entries under `drive/` and entries that mount a disk image (outside `vdrive/`)
    /// run with a true-drive 1541 as device 8.
    pub fn needs_drive(&self) -> bool {
        self.dir.starts_with("drive/")
            || self.dir == "drive"
            || (self.dir == "general/fuxxortest" && FUXXOR_DRIVE.contains(&self.prg.as_str()))
            || (self.disk_image().is_some() && !self.needs_vdrive())
    }

    /// TOD entries whose outcome depends on the mains phase (see [`MAINS_SENSITIVE`]).
    pub fn mains_sensitive(&self) -> bool {
        self.dir == "CIA/tod" && MAINS_SENSITIVE.contains(&self.prg.as_str())
    }

    /// Entries outside `drive/`/`vdrive/` that mount an image load their PRG from it
    /// (`LOAD"NAME",8,1` + `RUN`) – every such image holds the test program.
    pub fn loads_from_disk(&self) -> bool {
        self.disk_image().is_some()
            && !self.needs_vdrive()
            && !(self.dir.starts_with("drive/") || self.dir == "drive")
    }

    /// Entries under `vdrive/` run with a virtual drive as device 8 (KERNAL traps on,
    /// like VICE's default virtual device).
    pub fn needs_vdrive(&self) -> bool {
        self.dir.starts_with("vdrive/") || self.dir == "vdrive"
    }

    /// Cartridge image (`mountcrt:`), relative to the dir.
    pub fn cart_image(&self) -> Option<&str> {
        self.options
            .iter()
            .find_map(|o| o.strip_prefix("mountcrt:"))
    }

    /// Disk image to insert into drive 8 (`mountd64:`/`mountg64:`/`mountp64:`),
    /// relative to the dir.
    pub fn disk_image(&self) -> Option<&str> {
        self.options.iter().find_map(|o| mount_image(o))
    }

    pub fn cia_model(&self) -> CiaModel {
        if self.has("cia-new") {
            CiaModel::New
        } else {
            CiaModel::Old
        }
    }

    /// `vicii-new` entries run with the 8565, `vicii-ntsc` with the 6567R8 (with
    /// `vicii-new`: the 8562), `vicii-ntscold` with the 6567R56A, everything else with
    /// the 6569.
    pub fn vic_model(&self) -> VicModel {
        if let Some(m) = self.vic_override {
            return m;
        }
        if self.has("vicii-ntscold") {
            VicModel::Mos6567R56A
        } else if self.has("vicii-ntsc") && self.has("vicii-new") {
            VicModel::Mos8562
        } else if self.has("vicii-ntsc") {
            VicModel::Mos6567R8
        } else if self.has("vicii-new") {
            VicModel::Mos8565
        } else {
            VicModel::Mos6569
        }
    }

    /// `sid-new` entries run with the 8580, everything else with the 6581.
    pub fn sid_model(&self) -> SidModel {
        if self.has("sid-new") {
            SidModel::Mos8580
        } else {
            SidModel::Mos6581
        }
    }

    pub fn prg_path(&self, root: &Path) -> PathBuf {
        root.join(&self.dir).join(&self.prg)
    }

    /// Generic reference screenshot: named after the program, or after the cartridge
    /// image for entries that boot from it.
    pub fn generic_reference_path(&self, root: &Path) -> PathBuf {
        root.join(&self.dir)
            .join("references")
            .join(format!("{}.png", self.shot_name()))
    }

    fn shot_name(&self) -> &str {
        match self.cart_image() {
            Some(crt) if self.prg.is_empty() => crt,
            _ => &self.prg,
        }
    }

    /// Reference screenshot for the chip this entry runs on: `<name>-<chip>.png` if
    /// upstream has one (as the VICE testbench picks it), else the generic one.
    pub fn reference_path(&self, root: &Path) -> PathBuf {
        let refs = root.join(&self.dir).join("references");
        let name = self.shot_name();
        reference_suffixes(self.vic_model())
            .iter()
            .map(|sfx| refs.join(format!("{name}-{sfx}.png")))
            .find(|p| p.exists())
            .unwrap_or_else(|| self.generic_reference_path(root))
    }

    /// Set `no_reference`/`x64sc_reference` for the chip the entry runs on.
    fn find_reference(&mut self, root: &Path) {
        if self.kind != Kind::Screenshot {
            return;
        }
        let generic = self.generic_reference_path(root);
        let mut marker = generic.clone().into_os_string();
        marker.push(".missing");
        self.no_reference = Path::new(&marker).exists() && self.reference_path(root) == generic;
        self.x64sc_reference = self.no_reference && self.x64sc_reference_path(root).exists();
    }

    /// Stand-in reference made by x64sc for entries without an upstream one.
    pub fn x64sc_reference_path(&self, root: &Path) -> PathBuf {
        let mut p = self.generic_reference_path(root).into_os_string();
        p.push(".x64sc");
        PathBuf::from(p)
    }

    /// The reference a screenshot run is judged against: upstream, else x64sc's.
    pub fn judge_reference_path(&self, root: &Path) -> PathBuf {
        if self.x64sc_reference {
            self.x64sc_reference_path(root)
        } else {
            self.reference_path(root)
        }
    }
}

/// Chip-specific reference suffixes in lookup order (VICE testbench
/// `getscreenshotname`: exact subtype, early → plain 8565, NTSC → `-ntsc`/`-ntscold`).
pub fn reference_suffixes(m: VicModel) -> &'static [&'static str] {
    match m {
        VicModel::Mos6569 => &["6569"],
        VicModel::Mos8565 => &["8565"],
        VicModel::Mos8565Early => &["8565early", "8565"],
        VicModel::Mos8562 => &["8562", "ntsc"],
        VicModel::Mos6567R8 => &["6567", "ntsc"],
        VicModel::Mos6567R56A => &["ntscold"],
    }
}

/// Run PAL entries that don't ask for the 6569 (`vicii-old`) on `model` instead
/// (`testprogs --vic 8565early`): the testbench's video subtype on the command line.
pub fn set_vic_override(list: &mut [Entry], root: &Path, model: VicModel) {
    for e in list {
        if !e.has("vicii-old") && !e.vic_model().is_ntsc() {
            e.vic_override = Some(model);
            e.find_reference(root);
        }
    }
}

/// Disk image of a `mountd64:`/`mountg64:`/`mountp64:` option.
fn mount_image(opt: &str) -> Option<&str> {
    ["mountd64:", "mountg64:", "mountp64:"]
        .iter()
        .find_map(|p| opt.strip_prefix(p))
}

/// Parse a VICE test list (`c64-testlist.in`).
pub fn parse_list(text: &str) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split(',').map(str::trim).collect();
        if f.len() < 4 {
            continue;
        }
        // `./x/` is relative to `testbench/`, `../x/` to the testprogs root.
        let dir = match f[0].strip_prefix("./") {
            Some(r) => format!("testbench/{}", r.trim_end_matches('/')),
            None => f[0]
                .trim_start_matches("../")
                .trim_end_matches('/')
                .to_string(),
        };
        let kind = match f[2] {
            "exitcode" => Kind::Exitcode,
            "screenshot" => Kind::Screenshot,
            "interactive" => Kind::Interactive,
            "analyzer" => Kind::Analyzer,
            _ => continue,
        };
        let options: Vec<String> = f[4..].iter().map(|s| s.to_string()).collect();
        let expect = match options.iter().find_map(|o| o.strip_prefix("expect:")) {
            Some("error") => Expect::Error,
            Some("timeout") => Expect::Timeout,
            _ => Expect::Pass,
        };
        let mut id = format!("{dir}/{}", f[1]);
        if kind == Kind::Screenshot {
            id.push_str(":screenshot");
        }
        for o in &options {
            if o.starts_with("cia-") || o.starts_with("vicii-") || o.starts_with("sid-") {
                id.push('+');
                id.push_str(o);
            }
            // Same PRG with different disk images (d64/g64 variants) or cartridges.
            if let Some(img) = mount_image(o).or_else(|| o.strip_prefix("mountcrt:")) {
                id.push('@');
                id.push_str(img);
            }
        }
        let base = id.clone();
        let mut n = 2;
        while out.iter().any(|e| e.id == id) {
            id = format!("{base}#{n}");
            n += 1;
        }
        out.push(Entry {
            dir,
            prg: f[1].to_string(),
            kind,
            timeout: f[3].parse().unwrap_or(0),
            options,
            expect,
            id,
            no_reference: false,
            x64sc_reference: false,
            vic_override: None,
        });
    }
    out
}

/// Load and parse the test list of a testprogs checkout.
pub fn load_list(root: &Path) -> Result<Vec<Entry>, String> {
    let path = root.join(TESTLIST);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("{}: {e} (run `cargo xtask fetch`)", path.display()))?;
    let mut list = parse_list(&text);
    for e in &mut list {
        e.find_reference(root);
    }
    Ok(list)
}

/// A colour-index image in the VICE default ("normal" border) crop: 384 pixels wide,
/// 272 lines (PAL) or 247 (NTSC).
pub type Frame = Vec<u8>;

/// Index of the nearest Pepto colour and its squared distance.
fn nearest_pepto(rgb: [u8; 3]) -> (u8, u32) {
    let mut best = (0, u32::MAX);
    for (i, c) in PEPTO.iter().enumerate() {
        let d: u32 = (0..3)
            .map(|k| (rgb[k] as i32 - c[k] as i32).pow(2) as u32)
            .sum();
        if d < best.1 {
            best = (i as u8, d);
        }
    }
    best
}

/// Decode a reference PNG into colour indices (nearest Pepto colour).
pub fn load_reference(path: &Path) -> Result<Frame, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut dec = png::Decoder::new(std::io::BufReader::new(file));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("png too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (w, h) = (info.width as usize, info.height as usize);
    if w != VISIBLE_W || (h != VISIBLE_H && h != NTSC.visible_h) {
        return Err(format!(
            "{}: {w}×{h}, expected {VISIBLE_W}×{VISIBLE_H} or ×{}",
            path.display(),
            NTSC.visible_h
        ));
    }
    let ch = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Indexed => return Err("indexed PNG after EXPAND".into()),
    };
    let mut out = Vec::with_capacity(w * h);
    let mut worst = 0;
    for px in buf[..info.buffer_size()].chunks_exact(ch) {
        let rgb = if ch >= 3 {
            [px[0], px[1], px[2]]
        } else {
            [px[0]; 3]
        };
        let (i, d) = nearest_pepto(rgb);
        worst = worst.max(d);
        out.push(i);
    }
    if worst > 3 * 16 * 16 {
        return Err(format!("{}: not a Pepto-palette image", path.display()));
    }
    Ok(out)
}

/// What a screenshot taken now shows, like VICE's single draw buffer: lines the VIC
/// has already drawn this frame, the previous frame below (verify against x64sc).
pub fn current_frame(m: &C64) -> Frame {
    let vic = &m.bus.vic;
    let t = vic.timing();
    let x0 = t.column_of_x(t.visible_x);
    let mut out = Vec::with_capacity(t.visible_w * t.visible_h);
    for y in t.visible_y..t.visible_y + t.visible_h {
        // The NTSC crop wraps past the last line.
        let y = y % t.lines as usize;
        let fb = if (y as u16) < vic.line {
            &vic.fb
        } else {
            &vic.last_frame
        };
        out.extend(
            fb[y * t.fb_width + x0..][..t.visible_w]
                .iter()
                .map(|p| p & 0x0F),
        );
    }
    out
}

/// Result of comparing a frame with a reference.
#[derive(Clone, Debug)]
pub struct Mismatch {
    pub pixels: usize,
    /// First differing pixel (x, y) in the crop.
    pub first: (usize, usize),
    /// A small shift of our frame (dx, dy) that removes ≥ 90% of the differences.
    pub shift: Option<(i32, i32)>,
    /// Differing pixels left with that shift.
    pub shift_pixels: usize,
}

pub fn compare(ours: &[u8], reference: &[u8]) -> Option<Mismatch> {
    if ours.len() != reference.len() {
        return Some(Mismatch {
            pixels: reference.len(),
            first: (0, 0),
            shift: None,
            shift_pixels: reference.len(),
        });
    }
    let h = ours.len() / VISIBLE_W;
    let diff = |dx: i32, dy: i32| {
        let mut n = 0;
        let mut first = None;
        for y in 0..h as i32 {
            for x in 0..VISIBLE_W as i32 {
                let (sx, sy) = (x - dx, y - dy);
                if sx < 0 || sy < 0 || sx >= VISIBLE_W as i32 || sy >= h as i32 {
                    continue;
                }
                let a = ours[(sy as usize) * VISIBLE_W + sx as usize];
                let b = reference[(y as usize) * VISIBLE_W + x as usize];
                if a != b {
                    n += 1;
                    first.get_or_insert((x as usize, y as usize));
                }
            }
        }
        (n, first)
    };
    let (pixels, first) = diff(0, 0);
    let first = first?;
    // Best small shift, reported if it explains at least 90% of the differences.
    let mut best = (pixels, (0, 0));
    for dy in -2..=2 {
        for dx in -8..=8 {
            let n = diff(dx, dy).0;
            if n < best.0 {
                best = (n, (dx, dy));
            }
        }
    }
    Some(Mismatch {
        pixels,
        first,
        shift: (best.0 * 10 <= pixels).then_some(best.1),
        shift_pixels: best.0,
    })
}

/// Indexed PNG: ours | reference | difference (equal pixels dimmed, differing red).
pub fn diff_png(ours: &[u8], reference: &[u8]) -> Result<Vec<u8>, String> {
    if ours.len() != reference.len() {
        return Err("frames of different size".into());
    }
    let (w, h) = (VISIBLE_W * 3, ours.len() / VISIBLE_W);
    let mut data = Vec::with_capacity(w * h);
    for y in 0..h {
        let row = y * VISIBLE_W..(y + 1) * VISIBLE_W;
        data.extend_from_slice(&ours[row.clone()]);
        data.extend_from_slice(&reference[row.clone()]);
        data.extend(
            ours[row.clone()]
                .iter()
                .zip(&reference[row])
                .map(|(&a, &b)| if a == b { 16 + b } else { 32 }),
        );
    }
    let mut pal: Vec<u8> = PEPTO.concat();
    pal.extend(PEPTO.iter().flat_map(|c| c.map(|v| v / 4)));
    pal.extend([0xFF, 0x20, 0x20]);
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
    enc.set_color(png::ColorType::Indexed);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_palette(pal);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&data).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

#[derive(Clone, Debug)]
pub enum Outcome {
    Pass,
    /// Wrong exit code, early exit or screenshot mismatch.
    Fail(String),
    /// No $D7FF write before the timeout.
    Timeout,
    /// Could not run (missing PRG or reference, load error).
    Error(String),
}

impl Outcome {
    pub fn passed(&self) -> bool {
        matches!(self, Outcome::Pass)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Outcome::Pass => "PASS",
            Outcome::Fail(_) => "FAIL",
            Outcome::Timeout => "TIMEOUT",
            Outcome::Error(_) => "ERROR",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Run {
    pub outcome: Outcome,
    /// Cycles since power-on when the test ended.
    pub cycles: u64,
    pub exit_code: Option<u8>,
    /// Start-phase shift that produced this outcome (phase-sensitive tests).
    pub shift: u64,
    pub screen: Vec<String>,
    /// Screenshot tests: our frame, the reference and the mismatch (if any).
    pub frames: Option<(Frame, Frame)>,
    /// RAM at the end of the run (dropped by `run_all` after reporting).
    pub ram: Vec<u8>,
}

impl Run {
    fn empty() -> Run {
        Run {
            outcome: Outcome::Pass,
            cycles: 0,
            exit_code: None,
            shift: 0,
            screen: Vec::new(),
            frames: None,
            ram: Vec::new(),
        }
    }
}

/// Start states every test is cloned from: a C64 at READY, and (if a DOS ROM is
/// available) the same with a 1541 as device 8.
pub struct Booted {
    pub plain: C64,
    pub drive: Option<C64>,
    /// The same, booted on an NTSC machine (the KERNAL detects the system at boot).
    pub ntsc: C64,
    pub ntsc_drive: Option<C64>,
    /// The same on a 6567R56A (64 × 262), drive-less.
    pub ntsc_old: C64,
}

impl Booted {
    pub fn for_entry(&self, e: &Entry) -> Result<&C64, String> {
        let ntsc = e.vic_model().is_ntsc();
        if e.needs_drive() {
            if ntsc { &self.ntsc_drive } else { &self.drive }
                .as_ref()
                .ok_or_else(|| "no 1541 DOS ROM (badline roms fetch)".to_string())
        } else if e.vic_model() == VicModel::Mos6567R56A {
            Ok(&self.ntsc_old)
        } else if ntsc {
            Ok(&self.ntsc)
        } else {
            Ok(&self.plain)
        }
    }
}

/// Boot a C64 to READY (the start state every test is cloned from).
pub fn boot(
    roms: badline_core::c64::Roms,
    dos: Option<badline_core::drive::DosRom>,
) -> Result<Booted, String> {
    let ready = |mut m: C64| {
        if m.run_until_ready(5_000_000) {
            Ok(m)
        } else {
            Err("C64 did not reach READY".to_string())
        }
    };
    let new = |vic: VicModel| {
        let mut m = C64::new(roms.clone());
        m.set_vic_model(vic);
        m
    };
    let with_drive = |vic: VicModel| match &dos {
        Some(dos) => {
            let mut m = new(vic);
            m.set_drive(8, Some(dos.clone()));
            // Reproducible mechanics: 300 RPM, no wobble, no noise.
            m.set_drive_config(8, badline_core::drive::MechConfig::ideal());
            ready(m).map(Some)
        }
        None => Ok(None),
    };
    Ok(Booted {
        plain: ready(new(VicModel::Mos6569))?,
        drive: with_drive(VicModel::Mos6569)?,
        ntsc: ready(new(VicModel::Mos6567R8))?,
        ntsc_drive: with_drive(VicModel::Mos6567R8)?,
        ntsc_old: ready(new(VicModel::Mos6567R56A))?,
    })
}

fn run_once(booted: &C64, root: &Path, e: &Entry, prg: &[u8], shift: u64) -> Run {
    let mut m = match e.cart_image() {
        // Cartridge entries power on with the cartridge plugged in.
        Some(crt) => {
            let cart = std::fs::read(root.join(&e.dir).join(crt))
                .map_err(|err| format!("{crt}: {err}"))
                .and_then(|d| badline_core::media::crt::Crt::parse(&d))
                .and_then(|c| badline_core::c64::cart::Cartridge::from_crt(&c));
            let mut m = C64::new(booted.bus.roms.clone());
            m.set_vic_model(e.vic_model());
            match cart {
                Ok(c) => m.bus.set_cartridge(Some(c)),
                Err(err) => {
                    return Run {
                        outcome: Outcome::Error(format!("cartridge: {err}")),
                        ..Run::empty()
                    };
                }
            }
            if !prg.is_empty() && !m.run_until_ready(10_000_000) {
                return Run {
                    outcome: Outcome::Error("cartridge did not reach READY".into()),
                    ..Run::empty()
                };
            }
            m
        }
        None => booted.clone(),
    };
    m.set_cia_model(e.cia_model());
    m.set_vic_model(e.vic_model());
    m.set_sid_model(e.sid_model());
    if e.mains_sensitive() {
        m.shift_mains_phase(shift as u32);
    } else {
        m.run_cycles(shift);
    }
    let mut run = Run {
        outcome: Outcome::Pass,
        cycles: 0,
        exit_code: None,
        shift,
        screen: Vec::new(),
        frames: None,
        ram: Vec::new(),
    };
    if e.needs_vdrive() {
        let mut v = badline_core::vdrive::VDrive::new(8);
        if let Some(img) = e.disk_image() {
            let storage = std::fs::read(root.join(&e.dir).join(img))
                .map_err(|err| format!("{img}: {err}"))
                .and_then(|d| badline_core::vdrive::Storage::from_image(&d, false));
            match storage {
                Ok(st) => v.dos.storage = st,
                Err(err) => {
                    run.outcome = Outcome::Error(format!("disk: {err}"));
                    return run;
                }
            }
        }
        m.set_vdrive(8, Some(v));
    } else if let Some(img) = e.disk_image() {
        let disk = std::fs::read(root.join(&e.dir).join(img))
            .map_err(|err| format!("{img}: {err}"))
            .and_then(|d| badline_core::media::Disk::from_image(&d));
        match disk {
            Ok(d) => {
                if !m.attach_disk(8, Some(d)) {
                    run.outcome = Outcome::Error("disk image needs a drive".into());
                    return run;
                }
            }
            Err(err) => {
                run.outcome = Outcome::Error(format!("disk: {err}"));
                return run;
            }
        }
    }
    if e.loads_from_disk() {
        // The disk holds the test itself (`autostart/defaults` must be loaded from
        // disk); x64sc's testbench injects the PRG instead and fails it.
        let name = e.prg.trim_end_matches(".prg").to_ascii_uppercase();
        if let Err(err) = m.autoload_file(8, &name, e.timeout) {
            run.outcome = Outcome::Error(format!("load from disk: {err}"));
            return run;
        }
    } else if !prg.is_empty() {
        if let Err(err) = m.load_prg(prg) {
            run.outcome = Outcome::Error(format!("load: {err}"));
            return run;
        }
        m.type_text_buffered("RUN\n", 1_000_000);
    }
    let limit = e.timeout.max(m.cpu.cycles + 1);
    // Tick-exact stop at the $D7FF write: screenshot tests are judged at that moment.
    while m.bus.exit_code.is_none() && m.cpu.cycles < limit {
        m.tick();
    }
    run.cycles = m.cpu.cycles;
    run.exit_code = m.bus.exit_code;
    run.screen = m.screen_text();
    run.ram = m.bus.ram.to_vec();
    run.outcome = match e.kind {
        Kind::Screenshot => match load_reference(&e.judge_reference_path(root)) {
            Err(err) => Outcome::Error(err),
            Ok(reference) => {
                let ours = current_frame(&m);
                let mismatch = compare(&ours, &reference);
                run.frames = Some((ours, reference));
                match (mismatch, e.expect) {
                    (None, Expect::Error) => Outcome::Fail("screenshot matches".into()),
                    (Some(_), Expect::Error) | (None, _) => Outcome::Pass,
                    (Some(mm), _) => {
                        let mut s = format!(
                            "{} pixels differ, first at ({}, {})",
                            mm.pixels, mm.first.0, mm.first.1
                        );
                        if let Some((dx, dy)) = mm.shift {
                            s.push_str(&format!(
                                ", shifted by ({dx}, {dy}): {} differ",
                                mm.shift_pixels
                            ));
                        }
                        if run.exit_code.is_none() {
                            s.push_str(", no exit code before timeout");
                        }
                        Outcome::Fail(s)
                    }
                }
            }
        },
        _ => match (run.exit_code, e.expect) {
            (Some(0), Expect::Pass) | (None, Expect::Timeout) => Outcome::Pass,
            (Some(c), Expect::Error) if c != 0 => Outcome::Pass,
            (None, _) => Outcome::Timeout,
            (Some(c), _) => Outcome::Fail(format!("exit code ${c:02X}")),
        },
    };
    run
}

/// Run one entry (with start-phase retries for phase-sensitive tests).
pub fn run_entry(booted: &Booted, root: &Path, e: &Entry) -> Run {
    let prg = booted.for_entry(e).and_then(|m| {
        let prg = if e.prg.is_empty() {
            Vec::new()
        } else {
            std::fs::read(e.prg_path(root)).map_err(|err| err.to_string())?
        };
        Ok((m, prg))
    });
    let (booted, prg) = match prg {
        Ok(p) => p,
        Err(err) => {
            return Run {
                outcome: Outcome::Error(format!("{}: {err}", e.prg_path(root).display())),
                cycles: 0,
                exit_code: None,
                shift: 0,
                screen: Vec::new(),
                frames: None,
                ram: Vec::new(),
            };
        }
    };
    let shifts = if e.dir.contains("Lorenz") && PHASE_SENSITIVE.contains(&e.prg.as_str()) {
        PHASE_SHIFTS
    } else if e.mains_sensitive() {
        MAINS_SHIFTS
    } else {
        &[0]
    };
    let mut last = None;
    for &shift in shifts {
        let run = run_once(booted, root, e, &prg, shift);
        if run.outcome.passed() {
            return run;
        }
        last = Some(run);
    }
    last.unwrap()
}

/// Run entries on `workers` threads; `report` is called (serialised) after each one.
pub fn run_all(
    booted: &Booted,
    root: &Path,
    entries: &[Entry],
    workers: usize,
    report: impl FnMut(&Entry, &Run) + Send,
) -> Vec<Run> {
    // Longest timeouts first: the long runners (decimal-mode scanner, irqdma) bound
    // the wall time, so they must not start last.
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(entries[i].timeout));
    let next = AtomicUsize::new(0);
    let results = Mutex::new(vec![None; entries.len()]);
    let report = Mutex::new(report);
    std::thread::scope(|s| {
        for _ in 0..workers.max(1) {
            s.spawn(|| {
                loop {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&i) = order.get(n) else { break };
                    let e = &entries[i];
                    let mut run = run_entry(booted, root, e);
                    (report.lock().unwrap())(e, &run);
                    run.ram = Vec::new();
                    results.lock().unwrap()[i] = Some(run);
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap()
        .into_iter()
        .map(Option::unwrap)
        .collect()
}

/// Baseline tag of a test that is not expected to pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    /// Fails on badline (to be fixed).
    Fail,
    /// Fails on x64sc 3.10 too (reference or test may be wrong).
    ViceFails,
}

impl Tag {
    pub fn as_str(self) -> &'static str {
        match self {
            Tag::Fail => "fail",
            Tag::ViceFails => "vice-fails",
        }
    }
}

/// Expected failures: `<id> | <tag> | <reason>` per line, `#` comments.
#[derive(Clone, Debug, Default)]
pub struct Baseline {
    pub entries: BTreeMap<String, (Tag, String)>,
}

impl Baseline {
    pub fn parse(text: &str) -> Result<Baseline, String> {
        let mut b = Baseline::default();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut f = line.splitn(3, '|').map(str::trim);
            let id = f.next().unwrap_or_default().to_string();
            let tag = match f.next() {
                Some("fail") => Tag::Fail,
                Some("vice-fails") => Tag::ViceFails,
                t => return Err(format!("baseline line {}: bad tag {t:?}", n + 1)),
            };
            let reason = f.next().unwrap_or_default().to_string();
            b.entries.insert(id, (tag, reason));
        }
        Ok(b)
    }

    pub fn load(path: &Path) -> Result<Baseline, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => Baseline::parse(&t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Baseline::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn render(&self) -> String {
        let mut s = String::from(
            "# badline testprogs baseline: tests not expected to pass.\n\
             # <id> | fail | vice-fails | <reason>\n\
             # fail = badline bug to fix; vice-fails = x64sc 3.10 fails it too.\n",
        );
        for (id, (tag, reason)) in &self.entries {
            s.push_str(&format!("{id} | {} | {reason}\n", tag.as_str()));
        }
        s
    }
}

/// Short one-line description of a run for reports.
pub fn describe(run: &Run) -> String {
    let mut s = match &run.outcome {
        Outcome::Pass => String::new(),
        Outcome::Fail(why) | Outcome::Error(why) => why.clone(),
        Outcome::Timeout => "no exit code".into(),
    };
    if run.shift != 0 {
        s.push_str(&format!(" (start phase +{})", run.shift));
    }
    s
}
