//! Inspector (#80/#81): a panel beside the C64 picture for looking into the running
//! machine – CPU (disassembly around PC, registers, steps, breakpoints, history),
//! memory (hex with live change marks, edit in place), graphics (the VIC's
//! character set and sprites as it sees them) and cheats (value search over RAM
//! snapshots, freezing).
//!
//! The emulation thread runs the machine under the core debugger while the panel
//! is open and publishes a [`Snap`] per frame (and after every step); the panel
//! answers with [`DebugCmd`]s. A breakpoint stop pauses the machine like the pause
//! key, so the existing pause handling (hotkey, OSD) applies.

use super::ui::menu;
use crate::gui::theme as th;
use badline_core::c64::debug::{Kind, TraceEntry};
use badline_core::cpu::{Cpu, disasm};
use egui::{Color32, FontId, RichText, Sense};
use std::time::Instant;

/// Panel width in points.
pub const WIDTH: f32 = 480.0;

/// One breakpoint as the panel shows it.
#[derive(Clone, Debug)]
pub struct BreakInfo {
    pub id: u32,
    pub kind: Kind,
    pub from: u16,
    pub to: u16,
    pub enabled: bool,
    pub text: String,
}

/// Machine state for the panel (published by the emulation thread).
pub struct Snap {
    pub seq: u64,
    pub cpu: Cpu,
    pub line: u16,
    pub cycle: u8,
    /// Memory as the CPU sees it (side-effect free).
    pub mem: Box<[u8]>,
    /// RAM under everything.
    pub ram: Box<[u8]>,
    /// Colour RAM (low nibbles).
    pub color: Box<[u8]>,
    /// Character ROM (the VIC sees it at $1000/$9000 of banks 0 and 2).
    pub chargen: Box<[u8]>,
    /// VIC registers $D000-$D02E.
    pub vic: [u8; 0x2F],
    /// VIC bank base ($0000, $4000, $8000, $C000).
    pub bank: u16,
    pub history: Vec<TraceEntry>,
    pub breaks: Vec<BreakInfo>,
    /// Why the debugger stopped the machine (while it stays stopped).
    pub stopped: Option<String>,
    /// A remote monitor client drives the machine: run control is its.
    pub remote: bool,
    pub frozen: Vec<(u16, u8)>,
}

/// What the panel asks the emulation thread to do.
#[derive(Clone, Debug)]
pub enum DebugCmd {
    Continue,
    Pause,
    StepInto,
    StepOver,
    StepOut,
    /// Run to the end of the frame, then pause.
    Frame,
    /// Breakpoint from text (see [`parse_break`]).
    AddBreak(String),
    Toggle(u32),
    Remove(u32),
    /// Write a byte: through the CPU's view (I/O side effects) or straight into RAM.
    Poke {
        addr: u16,
        value: u8,
        ram: bool,
    },
    /// Hold a RAM byte at a value every frame (`None` lets it go).
    Freeze(u16, Option<u8>),
}

/// Parse a breakpoint: `[exec|read|write|access|raster] <from>[-<to>] [if <cond>]`.
/// Addresses are hex (`$` optional), raster lines decimal (`$` = hex). Without a
/// kind it is an execution breakpoint. Returns (kind, from, to, condition).
pub fn parse_break(text: &str) -> Result<(Kind, u16, u16, Option<String>), String> {
    let text = text.trim();
    let (main, cond) = match text.find(" if ") {
        Some(i) => (&text[..i], Some(text[i + 4..].trim().to_string())),
        None => (text, None),
    };
    let mut words = main.split_whitespace();
    let first = words.next().ok_or("empty breakpoint")?;
    let (kind, range) = match Kind::from_name(first) {
        Some(k) => (k, words.next().ok_or("address missing")?),
        None => (Kind::Exec, first),
    };
    if let Some(w) = words.next() {
        return Err(format!("unexpected '{w}' (conditions start with 'if')"));
    }
    let num = |s: &str| -> Result<u16, String> {
        let s = s.trim();
        let v = if let Some(h) = s.strip_prefix('$') {
            u32::from_str_radix(h, 16)
        } else if kind == Kind::Raster {
            s.parse()
        } else {
            u32::from_str_radix(s.trim_start_matches("0x"), 16)
        };
        v.ok()
            .and_then(|v| u16::try_from(v).ok())
            .ok_or_else(|| format!("bad number '{s}'"))
    };
    let (from, to) = match range.split_once('-') {
        Some((a, b)) => (num(a)?, num(b)?),
        None => (num(range)?, num(range)?),
    };
    if let Some(c) = &cond {
        badline_core::c64::debug::Cond::parse(c)?;
    }
    Ok((kind, from.min(to), from.max(to), cond))
}

/// Cheat search step: which candidates stay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheatOp {
    Equal(u8),
    Changed,
    Unchanged,
    Increased,
    Decreased,
}

/// Keep the addresses whose value moved from `base` to `now` as `op` says.
pub fn cheat_filter(cands: &[u16], base: &[u8], now: &[u8], op: CheatOp) -> Vec<u16> {
    cands
        .iter()
        .copied()
        .filter(|&a| {
            let (b, n) = (base[a as usize], now[a as usize]);
            match op {
                CheatOp::Equal(v) => n == v,
                CheatOp::Changed => n != b,
                CheatOp::Unchanged => n == b,
                CheatOp::Increased => n > b,
                CheatOp::Decreased => n < b,
            }
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Cpu,
    Memory,
    Graphics,
    Cheats,
}

/// Panel state (render thread).
pub struct Inspector {
    pub open: bool,
    tab: Tab,
    break_text: String,
    error: Option<String>,
    mem_addr: u16,
    addr_text: String,
    mem_ram: bool,
    selected: Option<u16>,
    set_text: String,
    /// Wheel movement not turned into rows yet (points).
    scroll: f32,
    /// Change marks: last value seen and when it changed.
    prev: Option<Box<[u8]>>,
    changed_at: Box<[f32]>,
    seen_seq: u64,
    t0: Instant,
    /// Character set address (None = the VIC's own).
    char_addr: Option<u16>,
    charset_tex: Option<egui::TextureHandle>,
    sprite_tex: Vec<egui::TextureHandle>,
    cheat_text: String,
    cands: Option<Vec<u16>>,
    base: Option<Box<[u8]>>,
}

impl Default for Inspector {
    fn default() -> Self {
        Inspector {
            open: false,
            tab: Tab::Cpu,
            break_text: String::new(),
            error: None,
            mem_addr: 0x0800,
            addr_text: "0800".into(),
            mem_ram: false,
            selected: None,
            set_text: String::new(),
            scroll: 0.0,
            prev: None,
            changed_at: vec![f32::NEG_INFINITY; 0x10000].into_boxed_slice(),
            seen_seq: 0,
            t0: Instant::now(),
            char_addr: None,
            charset_tex: None,
            sprite_tex: Vec::new(),
            cheat_text: String::new(),
            cands: None,
            base: None,
        }
    }
}

fn mono(s: impl Into<String>) -> RichText {
    RichText::new(s.into()).font(FontId::new(13.0, menu::body_family()))
}

fn rgb(p: &[[u8; 3]; 16], c: u8) -> Color32 {
    let [r, g, b] = p[(c & 15) as usize];
    Color32::from_rgb(r, g, b)
}

impl Inspector {
    /// Switch to a tab by name (cpu, memory, graphics, cheats); `false` = unknown.
    pub fn set_tab(&mut self, name: &str) -> bool {
        self.tab = match name {
            "cpu" => Tab::Cpu,
            "memory" => Tab::Memory,
            "graphics" => Tab::Graphics,
            "cheats" => Tab::Cheats,
            _ => return false,
        };
        true
    }

    /// Draw the panel into `rect`; returns the commands for the emulation thread.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        rect: egui::Rect,
        snap: Option<&Snap>,
        paused: bool,
        palette: &[[u8; 3]; 16],
    ) -> Vec<DebugCmd> {
        let mut cmds = Vec::new();
        if let Some(s) = snap {
            self.track_changes(s);
        }
        egui::Area::new(egui::Id::unique("inspector"))
            .fixed_pos(rect.min)
            .constrain(false)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                ui.set_min_size(rect.size());
                ui.set_max_size(rect.size());
                ui.set_clip_rect(rect);
                ui.painter().rect_filled(rect, 0.0, th::screen());
                ui.painter().line_segment(
                    [rect.left_top(), rect.left_bottom()],
                    egui::Stroke::new(2.0, th::border()),
                );
                egui::Frame::new()
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.visuals_mut().override_text_color = Some(th::text());
                        ui.horizontal(|ui| {
                            for (t, name) in [
                                (Tab::Cpu, "CPU"),
                                (Tab::Memory, "MEMORY"),
                                (Tab::Graphics, "GRAPHICS"),
                                (Tab::Cheats, "CHEATS"),
                            ] {
                                if ui.selectable_label(self.tab == t, mono(name)).clicked() {
                                    self.tab = t;
                                }
                            }
                        });
                        ui.separator();
                        let Some(s) = snap else {
                            ui.label(mono("waiting for the machine …"));
                            return;
                        };
                        match self.tab {
                            Tab::Cpu => self.cpu_tab(ui, s, paused, &mut cmds),
                            Tab::Memory => self.memory_tab(ui, s, &mut cmds),
                            Tab::Graphics => self.graphics_tab(ui, s, palette),
                            Tab::Cheats => self.cheats_tab(ui, s, &mut cmds),
                        }
                    });
            });
        cmds
    }

    /// Note when bytes changed (for the fading marks in the memory view).
    fn track_changes(&mut self, s: &Snap) {
        if s.seq == self.seen_seq {
            return;
        }
        self.seen_seq = s.seq;
        let now = self.t0.elapsed().as_secs_f32();
        if let Some(prev) = &self.prev {
            for (i, (a, b)) in prev.iter().zip(s.mem.iter()).enumerate() {
                if a != b {
                    self.changed_at[i] = now;
                }
            }
        }
        self.prev = Some(s.mem.clone());
    }

    fn cpu_tab(&mut self, ui: &mut egui::Ui, s: &Snap, paused: bool, cmds: &mut Vec<DebugCmd>) {
        ui.add_enabled_ui(!s.remote, |ui| {
            ui.horizontal_wrapped(|ui| {
                if paused {
                    if ui.button(mono("Run")).clicked() {
                        cmds.push(DebugCmd::Continue);
                    }
                } else if ui.button(mono("Pause")).clicked() {
                    cmds.push(DebugCmd::Pause);
                }
                for (label, c) in [
                    ("Step", DebugCmd::StepInto),
                    ("Over", DebugCmd::StepOver),
                    ("Out", DebugCmd::StepOut),
                    ("Frame", DebugCmd::Frame),
                ] {
                    if ui.button(mono(label)).clicked() {
                        cmds.push(c);
                    }
                }
            });
        });
        if s.remote {
            ui.label(
                mono("A remote debugger is connected – it controls the run.").color(th::warn()),
            );
        }
        let state = match (&s.stopped, paused) {
            (Some(why), true) => format!("stopped: {why}"),
            (_, true) => "paused".into(),
            _ => "running".into(),
        };
        ui.label(mono(state).color(if paused { th::warn() } else { th::section() }));
        let c = &s.cpu;
        let flags: String = "NV-BDIZC"
            .chars()
            .enumerate()
            .map(|(i, f)| if c.p & (0x80 >> i) != 0 { f } else { '.' })
            .collect();
        ui.label(mono(format!(
            "PC {:04X}  A {:02X}  X {:02X}  Y {:02X}  SP {:02X}  {flags}",
            c.pc, c.a, c.x, c.y, c.s
        )));
        ui.label(
            mono(format!(
                "line {:3}  cycle {:2}  clock {}",
                s.line, s.cycle, c.cycles
            ))
            .color(th::section()),
        );
        ui.separator();
        // Disassembly: the last instructions from the history, then from PC on.
        let exec_at = |a: u16| {
            s.breaks
                .iter()
                .find(|b| b.kind == Kind::Exec && b.from <= a && a <= b.to)
        };
        // Forward from PC; above it the instructions that ran before (from the
        // history, those below PC that the listing does not show anyway).
        let mut fwd: Vec<u16> = Vec::new();
        let mut a = c.pc;
        for _ in 0..18 {
            fwd.push(a);
            let (_, len) = disasm::disassemble(a, |x| s.mem[x as usize]);
            a = a.wrapping_add(len);
        }
        let mut back: Vec<u16> = Vec::new();
        for e in s.history.iter().rev() {
            if back.len() == 6 {
                break;
            }
            if !fwd.contains(&e.pc) && !back.contains(&e.pc) {
                back.push(e.pc);
            }
        }
        back.reverse();
        let mut lines: Vec<(u16, bool)> = back.iter().map(|&a| (a, false)).collect();
        lines.extend(fwd.iter().enumerate().map(|(i, &a)| (a, i == 0)));
        for (addr, current) in lines {
            let (text, _) = disasm::disassemble(addr, |x| s.mem[x as usize]);
            let bp = exec_at(addr);
            let mark = match bp {
                Some(b) if b.enabled => "●",
                Some(_) => "○",
                None => " ",
            };
            let cursor = if current { "▶" } else { " " };
            let mut t = mono(format!("{mark}{cursor} {addr:04X}  {text}"));
            if current {
                t = t.color(th::warn());
            } else if back.contains(&addr) {
                t = t.color(th::section());
            }
            let r = ui.add(egui::Label::new(t).sense(Sense::click()));
            if r.clicked() {
                match bp {
                    Some(b) => cmds.push(DebugCmd::Remove(b.id)),
                    None => cmds.push(DebugCmd::AddBreak(format!("exec ${addr:04X}"))),
                }
            }
            r.on_hover_text("click: breakpoint on/off");
        }
        ui.separator();
        ui.label(mono("BREAKPOINTS").color(th::section()));
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.break_text)
                    .font(FontId::new(13.0, menu::body_family()))
                    .hint_text("write d020 if A == 0 · raster 100 · c000-c0ff")
                    .desired_width(300.0),
            );
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button(mono("Add")).clicked() || enter) && !self.break_text.trim().is_empty() {
                match parse_break(&self.break_text) {
                    Ok(_) => {
                        cmds.push(DebugCmd::AddBreak(self.break_text.clone()));
                        self.break_text.clear();
                        self.error = None;
                    }
                    Err(e) => self.error = Some(e),
                }
            }
        });
        if let Some(e) = &self.error {
            ui.label(mono(e).color(th::warn()));
        }
        for b in &s.breaks {
            ui.horizontal(|ui| {
                let mut on = b.enabled;
                if ui.checkbox(&mut on, "").changed() {
                    cmds.push(DebugCmd::Toggle(b.id));
                }
                ui.label(mono(&b.text));
                if ui.small_button("x").clicked() {
                    cmds.push(DebugCmd::Remove(b.id));
                }
            });
        }
    }

    fn memory_tab(&mut self, ui: &mut egui::Ui, s: &Snap, cmds: &mut Vec<DebugCmd>) {
        ui.horizontal(|ui| {
            ui.label(mono("at $"));
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.addr_text)
                    .font(FontId::new(13.0, menu::body_family()))
                    .desired_width(50.0),
            );
            if r.changed()
                && let Ok(a) = u16::from_str_radix(self.addr_text.trim(), 16)
            {
                self.mem_addr = a & 0xFFF8;
            }
            for (label, d) in [
                ("◀◀", -0x400i32),
                ("◀", -0x100),
                ("▶", 0x100),
                ("▶▶", 0x400),
            ] {
                if ui.button(mono(label)).clicked() {
                    self.mem_addr = (self.mem_addr as i32 + d) as u16;
                    self.addr_text = format!("{:04X}", self.mem_addr);
                }
            }
            ui.selectable_value(&mut self.mem_ram, false, mono("CPU"))
                .on_hover_text("memory as the CPU sees it (ROM, I/O)");
            ui.selectable_value(&mut self.mem_ram, true, mono("RAM"))
                .on_hover_text("the RAM under ROM and I/O");
        });
        let mem = if self.mem_ram { &s.ram } else { &s.mem };
        let now = self.t0.elapsed().as_secs_f32();
        // 24 rows of 8 bytes from the chosen address; the wheel scrolls by rows.
        let area = ui
            .vertical(|ui| {
                for row in 0..24u16 {
                    let base = self.mem_addr.wrapping_add(row * 8);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label(mono(format!("{base:04X}")).color(th::section()));
                        for i in 0..8u16 {
                            let a = base.wrapping_add(i);
                            let v = mem[a as usize];
                            let age = now - self.changed_at[a as usize];
                            let mut t = mono(format!("{v:02X}"));
                            if age < 1.0 && !self.mem_ram {
                                let k = (1.0 - age).clamp(0.0, 1.0);
                                t = t.background_color(Color32::from_rgba_unmultiplied(
                                    205,
                                    214,
                                    128,
                                    (k * 160.0) as u8,
                                ));
                            }
                            if self.selected == Some(a) {
                                t = t.color(th::warn()).underline();
                            }
                            if ui.add(egui::Label::new(t).sense(Sense::click())).clicked() {
                                self.selected = Some(a);
                                self.set_text = format!("{v:02X}");
                            }
                        }
                        let text: String = (0..8u16)
                            .map(|i| {
                                let v = mem[base.wrapping_add(i) as usize];
                                if (0x20..0x7F).contains(&v) {
                                    v as char
                                } else {
                                    '.'
                                }
                            })
                            .collect();
                        ui.label(mono(text).color(th::section()));
                    });
                }
            })
            .response;
        if area.contains_pointer() {
            self.scroll += ui.input(|i| i.smooth_scroll_delta.y);
            let rows = (self.scroll / 17.0).trunc() as i32;
            if rows != 0 {
                self.scroll -= rows as f32 * 17.0;
                self.mem_addr = self.mem_addr.wrapping_add((-rows * 8) as u16);
                self.addr_text = format!("{:04X}", self.mem_addr);
            }
        }
        if let Some(a) = self.selected {
            ui.horizontal(|ui| {
                ui.label(mono(format!("${a:04X} =")));
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.set_text)
                        .font(FontId::new(13.0, menu::body_family()))
                        .desired_width(40.0),
                );
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button(mono("Set")).clicked() || enter)
                    && let Ok(v) = u8::from_str_radix(self.set_text.trim(), 16)
                {
                    cmds.push(DebugCmd::Poke {
                        addr: a,
                        value: v,
                        ram: self.mem_ram,
                    });
                    self.selected = Some(a.wrapping_add(1));
                    self.set_text = format!("{:02X}", mem[a.wrapping_add(1) as usize]);
                }
                if ui.button(mono("Freeze")).clicked()
                    && let Ok(v) = u8::from_str_radix(self.set_text.trim(), 16)
                {
                    cmds.push(DebugCmd::Freeze(a, Some(v)));
                }
            });
        }
    }

    fn graphics_tab(&mut self, ui: &mut egui::Ui, s: &Snap, palette: &[[u8; 3]; 16]) {
        let v = &s.vic;
        let (d011, d016, d018) = (v[0x11], v[0x16], v[0x18]);
        let (ecm, bmm, mcm) = (d011 & 0x40 != 0, d011 & 0x20 != 0, d016 & 0x10 != 0);
        let mode = match (ecm, bmm, mcm) {
            (false, false, false) => "text",
            (false, false, true) => "multicolor text",
            (false, true, false) => "hires bitmap",
            (false, true, true) => "multicolor bitmap",
            (true, false, false) => "extended colour text",
            _ => "invalid mode",
        };
        let screen = s.bank + ((d018 >> 4) as u16) * 0x400;
        let own_chars = s.bank + ((d018 >> 1) & 7) as u16 * 0x800;
        ui.label(mono(format!(
            "bank ${:04X}  screen ${screen:04X}  {mode}",
            s.bank
        )));
        if bmm {
            ui.label(mono(format!(
                "bitmap ${:04X}",
                s.bank + ((d018 >> 3) & 1) as u16 * 0x2000
            )));
        }
        // The VIC's view: RAM of its bank, character ROM at $1000-$1FFF of banks 0, 2.
        let vic_read = |a: u16| -> u8 {
            let off = a & 0x3FFF;
            let base = a & 0xC000;
            if (base == 0x0000 || base == 0x8000) && (off & 0x3000) == 0x1000 {
                s.chargen[(off & 0x0FFF) as usize]
            } else {
                s.ram[a as usize]
            }
        };
        let chars = self.char_addr.unwrap_or(own_chars);
        ui.horizontal(|ui| {
            ui.label(mono(format!("charset ${chars:04X}")));
            if ui.button(mono("◀")).clicked() {
                self.char_addr = Some(chars.wrapping_sub(0x800));
            }
            if ui.button(mono("▶")).clicked() {
                self.char_addr = Some(chars.wrapping_add(0x800));
            }
            if ui
                .selectable_label(self.char_addr.is_none(), mono("VIC's"))
                .clicked()
            {
                self.char_addr = None;
            }
        });
        // 16 × 16 characters, colours as the VIC would use them for colour 1.
        let (bg, c1, c2, fg) = (v[0x21], v[0x22], v[0x23], 1u8);
        let mut img = egui::ColorImage::new([128, 128], vec![Color32::BLACK; 128 * 128]);
        for ch in 0..256u16 {
            let (cx, cy) = ((ch % 16) as usize * 8, (ch / 16) as usize * 8);
            for row in 0..8u16 {
                let byte = vic_read(chars.wrapping_add(ch * 8 + row));
                for px in 0..8 {
                    let col = if mcm && !bmm {
                        match (byte >> (6 - (px & 6))) & 3 {
                            0 => bg,
                            1 => c1,
                            2 => c2,
                            _ => fg,
                        }
                    } else if byte & (0x80 >> px) != 0 {
                        fg
                    } else {
                        bg
                    };
                    img.pixels[(cy + row as usize) * 128 + cx + px] = rgb(palette, col);
                }
            }
        }
        let tex = match &mut self.charset_tex {
            Some(t) => {
                t.set(img, egui::TextureOptions::NEAREST);
                t
            }
            None => self.charset_tex.insert(ui.ctx().load_texture(
                "inspector-charset",
                img,
                egui::TextureOptions::NEAREST,
            )),
        };
        ui.add(egui::Image::new(&*tex).fit_to_exact_size(egui::vec2(256.0, 256.0)));
        ui.separator();
        ui.label(mono("SPRITES").color(th::section()));
        let enabled = v[0x15];
        let msb = v[0x10];
        let mc = v[0x1C];
        let (m1, m2) = (v[0x25], v[0x26]);
        egui::Grid::new("inspector-sprites")
            .spacing([18.0, 6.0])
            .show(ui, |ui| {
                for n in 0..8usize {
                    let ptr = vic_read(screen.wrapping_add(0x3F8 + n as u16));
                    let data = s.bank.wrapping_add(ptr as u16 * 64);
                    let colour = v[0x27 + n];
                    let mut img = egui::ColorImage::new([24, 21], vec![rgb(palette, bg); 24 * 21]);
                    for y in 0..21u16 {
                        for xb in 0..3u16 {
                            let byte = vic_read(data.wrapping_add(y * 3 + xb));
                            for px in 0..8usize {
                                let col = if mc & (1 << n) != 0 {
                                    match (byte >> (6 - (px & 6))) & 3 {
                                        0 => None,
                                        1 => Some(m1),
                                        2 => Some(colour),
                                        _ => Some(m2),
                                    }
                                } else if byte & (0x80 >> px) != 0 {
                                    Some(colour)
                                } else {
                                    None
                                };
                                if let Some(c) = col {
                                    img.pixels[y as usize * 24 + xb as usize * 8 + px] =
                                        rgb(palette, c);
                                }
                            }
                        }
                    }
                    if self.sprite_tex.len() <= n {
                        self.sprite_tex.push(ui.ctx().load_texture(
                            format!("inspector-sprite{n}"),
                            img,
                            egui::TextureOptions::NEAREST,
                        ));
                    } else {
                        self.sprite_tex[n].set(img, egui::TextureOptions::NEAREST);
                    }
                    let x = v[n * 2] as u16 | if msb & (1 << n) != 0 { 0x100 } else { 0 };
                    let y = v[n * 2 + 1];
                    ui.vertical(|ui| {
                        ui.add(
                            egui::Image::new(&self.sprite_tex[n])
                                .fit_to_exact_size(egui::vec2(48.0, 42.0)),
                        );
                        let on = enabled & (1 << n) != 0;
                        ui.label(mono(format!("#{n} {x},{y}")).size(12.0).color(if on {
                            th::text()
                        } else {
                            th::line()
                        }))
                        .on_hover_text(format!(
                            "sprite {n}: {} · data ${data:04X} (pointer ${ptr:02X}) · {}",
                            if on { "on" } else { "off" },
                            if mc & (1 << n) != 0 {
                                "multicolor"
                            } else {
                                "hires"
                            }
                        ));
                    });
                    if n == 3 {
                        ui.end_row();
                    }
                }
            });
    }

    fn cheats_tab(&mut self, ui: &mut egui::Ui, s: &Snap, cmds: &mut Vec<DebugCmd>) {
        ui.label(
            mono("Find a counter (lives, energy …): start a search, play, then keep what changed the way the counter did.")
                .color(th::section()),
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button(mono("New search")).clicked() {
                self.cands = Some((0x0002..=0xFFFFu16).collect());
                self.base = Some(s.ram.clone());
            }
            let Some(cands) = &self.cands else { return };
            let base = self.base.as_ref().expect("set with the candidates");
            let mut op = None;
            ui.label(mono("value"));
            ui.add(
                egui::TextEdit::singleline(&mut self.cheat_text)
                    .font(FontId::new(13.0, menu::body_family()))
                    .desired_width(40.0)
                    .hint_text("dec"),
            );
            if ui.button(mono("=")).clicked()
                && let Some(v) = parse_value(&self.cheat_text)
            {
                op = Some(CheatOp::Equal(v));
            }
            for (label, o) in [
                ("changed", CheatOp::Changed),
                ("same", CheatOp::Unchanged),
                ("up", CheatOp::Increased),
                ("down", CheatOp::Decreased),
            ] {
                if ui.button(mono(label)).clicked() {
                    op = Some(o);
                }
            }
            if let Some(op) = op {
                let kept = cheat_filter(cands, base, &s.ram, op);
                self.cands = Some(kept);
                self.base = Some(s.ram.clone());
            }
        });
        if let Some(cands) = &self.cands {
            ui.label(mono(format!("{} candidates", cands.len())));
            egui::ScrollArea::vertical()
                .max_height(260.0)
                .id_salt("cheat-cands")
                .show(ui, |ui| {
                    for &a in cands.iter().take(60) {
                        ui.horizontal(|ui| {
                            let now = s.ram[a as usize];
                            let was = self.base.as_ref().map_or(now, |b| b[a as usize]);
                            ui.label(mono(format!("${a:04X}  {was:3} → {now:3}")));
                            if ui.small_button("freeze").clicked() {
                                cmds.push(DebugCmd::Freeze(a, Some(now)));
                            }
                            if ui.small_button("set 99").clicked() {
                                cmds.push(DebugCmd::Poke {
                                    addr: a,
                                    value: 99,
                                    ram: true,
                                });
                            }
                        });
                    }
                });
        }
        ui.separator();
        ui.label(mono("FROZEN").color(th::section()));
        if s.frozen.is_empty() {
            ui.label(mono("nothing frozen").color(th::line()));
        }
        for &(a, v) in &s.frozen {
            ui.horizontal(|ui| {
                ui.label(mono(format!("${a:04X} = {v} (${v:02X})")));
                if ui.small_button("x").clicked() {
                    cmds.push(DebugCmd::Freeze(a, None));
                }
            });
        }
    }
}

/// Decimal, or hex with `$`.
fn parse_value(t: &str) -> Option<u8> {
    let t = t.trim();
    match t.strip_prefix('$') {
        Some(h) => u8::from_str_radix(h, 16).ok(),
        None => t.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoint_text() {
        assert_eq!(
            parse_break("c000").unwrap(),
            (Kind::Exec, 0xC000, 0xC000, None)
        );
        assert_eq!(
            parse_break("write $d020 if A == 0").unwrap(),
            (Kind::Write, 0xD020, 0xD020, Some("A == 0".into()))
        );
        assert_eq!(parse_break("raster 100-120").unwrap().1, 100);
        assert_eq!(parse_break("raster $30").unwrap().1, 0x30);
        assert_eq!(
            parse_break("rw 0400-07e7").unwrap(),
            (Kind::Access, 0x400, 0x7E7, None)
        );
        assert!(parse_break("write").is_err());
        assert!(parse_break("exec 1000 junk").is_err());
        assert!(parse_break("exec 1000 if Q").is_err());
        assert!(parse_break("exec 12345").is_err());
    }

    #[test]
    fn cheat_search_narrows_down() {
        let mut base = vec![0u8; 0x10000];
        let mut now = base.clone();
        base[0x1000] = 3;
        now[0x1000] = 2;
        base[0x2000] = 5;
        now[0x2000] = 6;
        let all: Vec<u16> = (0..=0xFFFF).collect();
        assert_eq!(
            cheat_filter(&all, &base, &now, CheatOp::Decreased),
            [0x1000]
        );
        assert_eq!(
            cheat_filter(&all, &base, &now, CheatOp::Changed),
            [0x1000, 0x2000]
        );
        assert_eq!(cheat_filter(&all, &base, &now, CheatOp::Equal(6)), [0x2000]);
        assert_eq!(
            cheat_filter(&all, &base, &now, CheatOp::Unchanged).len(),
            0x10000 - 2
        );
        assert_eq!(parse_value("$1f"), Some(31));
        assert_eq!(parse_value("12"), Some(12));
    }
}
