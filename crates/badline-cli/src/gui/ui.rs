//! egui overlay (F12 / mouse at the top edge), status line, write-back prompt and
//! ROM dialog. Style "A": dark translucent glass, C64 light blue accents, Pixelify
//! Sans (OFL, `assets/fonts`) for headings, navigation, buttons and the status line.

use badline_core::c64::sid::{Board, SidModel};
use badline_core::c64::vic::VicModel;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{
    Align, Align2, Color32, CornerRadius, FontFamily, Frame, Layout, Margin, RichText, Stroke, Vec2,
};

use super::config::{Config, DriveMode, KeyboardMode};
use super::emu::{Cmd, DriveStatus, Status, TapeStatus};
use badline_core::c64::datasette::Button as TapeKey;

/// C64 light blue ($6C5EB5) and the lighter accent of the mockup.
const LBLUE: Color32 = Color32::from_rgb(0x6C, 0x5E, 0xB5);
pub(super) const ACCENT: Color32 = Color32::from_rgb(0x8F, 0x84, 0xE8);
pub(super) const PANEL: Color32 = Color32::from_rgba_premultiplied(13, 13, 21, 236);
pub(super) const MUTED: Color32 = Color32::from_rgb(0x88, 0x88, 0x99);
const LED_RED: Color32 = Color32::from_rgb(0xFF, 0x3B, 0x30);
const WARN: Color32 = Color32::from_rgb(0xFF, 0xCF, 0x7A);
/// Status line height (points).
pub const STATUS_H: f32 = 24.0;

/// File types the browser offers.
/// Media the browser lists: archive media plus pictures (PNG → Koala, #6) – those
/// stay out of `archive::MEDIA_EXT` so screenshots in a game zip don't count.
pub const MEDIA_EXT: [&str; 14] = {
    let a = crate::archive::MEDIA_EXT;
    [
        a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9], a[10], "png", "koa", "kla",
    ]
};
/// How long the start hotkey card stays.
const HINTS_TIME: std::time::Duration = std::time::Duration::from_secs(12);
const DISK_EXT: [&str; 6] = ["d64", "g64", "scp", "p64", "nib", "nbz"];

fn pixel() -> FontFamily {
    FontFamily::Name("pixel".into())
}

pub(super) fn px(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).family(pixel()).size(size)
}

/// Install Pixelify Sans and the style-A visuals.
pub fn setup(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "pixelify".into(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../../assets/fonts/PixelifySans.ttf"
        ))),
    );
    // Arrows (→ ↑ ←) only exist in the monospace default font: fall back to it.
    let prop = fonts.families.entry(FontFamily::Proportional).or_default();
    prop.push("Hack".into());
    let mut fam = vec!["pixelify".to_string()];
    fam.extend(prop.iter().cloned());
    fonts.families.insert(pixel(), fam);
    ctx.set_fonts(fonts);

    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = Color32::from_rgb(22, 22, 34);
    v.window_corner_radius = CornerRadius::same(12);
    v.selection.bg_fill = LBLUE;
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    v.hyperlink_color = ACCENT;
    v.widgets.inactive.weak_bg_fill = Color32::from_white_alpha(18);
    v.widgets.inactive.bg_fill = Color32::from_white_alpha(18);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgba_unmultiplied(108, 94, 181, 120);
    v.widgets.hovered.bg_fill = Color32::from_rgba_unmultiplied(108, 94, 181, 120);
    v.widgets.active.weak_bg_fill = LBLUE;
    v.widgets.active.bg_fill = LBLUE;
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
    ] {
        w.corner_radius = CornerRadius::same(6);
    }
    ctx.set_visuals(v);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 5.0);
        s.spacing.button_padding = Vec2::new(9.0, 3.0);
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Media,
    Drives,
    Machine,
    Input,
    Video,
    Audio,
    States,
    Keys,
}

impl Page {
    const NAV: [(Page, &'static str); 7] = [
        (Page::Media, "Media"),
        (Page::Drives, "Drives"),
        (Page::Machine, "Machine"),
        (Page::Input, "Input"),
        (Page::Video, "Video"),
        (Page::Audio, "Audio"),
        (Page::States, "States"),
    ];
}

/// What the UI asks the app to do.
#[derive(Debug)]
pub enum Action {
    Emu(Cmd),
    Screenshot,
    /// Rip graphics and music into the screenshot folder (#92).
    Rip,
    /// Download the stock ROMs while running (system check).
    FetchRoms,
    Fullscreen,
    /// Open the display setup.
    DisplaySetup,
    SwapPorts,
    /// Settings changed (apply renderer/keyboard options, save later).
    Config,
    /// Black frame insertion was switched (apply, then tell whether it is active).
    Bfi,
    /// The app menu entry was switched on/off (Linux).
    AppMenu,
    /// Ask GitHub for a newer release (#129 – only on this button).
    CheckUpdate,
    /// Download, verify and install the release found.
    InstallUpdate,
    /// "Restart now" was pressed (the app asks about unsaved media first).
    RestartUpdated,
    /// Quit and start the installed version (after the media prompt).
    RestartNow,
    Quit,
}

/// Updater state shown on the Machine page (#129).
#[derive(Clone, Debug, Default)]
pub enum UpdateView {
    #[default]
    Idle,
    Checking,
    Newest,
    /// `can`: badline may replace itself (else why not – a package manager's
    /// install only gets the release link).
    Available {
        tag: String,
        page: String,
        can: Result<(), String>,
    },
    Installing(String),
    Installed(String),
    Failed(String),
}

/// An action held back until the user decided about unsaved disks.
#[derive(Debug)]
enum Pending {
    Emu(Cmd),
    Quit,
    Restart,
}

#[derive(Debug)]
struct Prompt {
    devs: Vec<(u8, Option<PathBuf>)>,
    /// The cartridge's flash changed: its file (if any).
    cart: Option<Option<PathBuf>>,
    /// The datasette recorded since the last save: its file (if any).
    tape: Option<Option<PathBuf>>,
    then: Pending,
}

/// Per-frame data the UI shows.
pub struct View<'a> {
    pub checks: &'a [super::syscheck::Check],
    pub status: &'a Status,
    pub speed: f32,
    pub fps: f32,
    /// Display sync strategy and measured rate (`lock2 99.98 Hz`).
    pub sync: &'a str,
    pub warp: bool,
    pub paused: bool,
    pub pads: &'a [String],
    pub message: Option<&'a str>,
    /// Seconds until the message expires (fade-out).
    pub message_left: f32,
    pub fullscreen: bool,
    /// The display setup runs (its panel owns the bottom; no start card).
    pub setup: bool,
    /// Display telemetry box lines (Alt+T), empty = hidden.
    pub telemetry: &'a [String],
    /// The C64 picture in the window (points); the status line sits inside it.
    pub picture: egui::Rect,
}

pub struct Ui {
    pub open: bool,
    /// Updater state (set by the app).
    pub update: UpdateView,
    /// Keys page: waiting for a key chord (false) or pad button (true) to bind.
    capture: Option<(super::hotkeys::Hot, bool)>,
    /// Keys page keymap (#16): C64 target waiting for the PC key to put it on.
    map_capture: Option<String>,
    /// Keymap picture: the clicked C64 key gets SHIFT added.
    map_shift: bool,
    /// The start hotkey card shows until then (or until the overlay opens).
    hints_until: Option<std::time::Instant>,
    /// Screenshot folder being edited on the video page.
    shot_dir: Option<String>,
    page: Page,
    browser: FileBrowser,
    prompt: Option<Prompt>,
    /// Drive whose directory the drive page shows.
    list_dev: u8,
    /// Where the next browser pick goes (drive page "Insert…").
    pick_for: Option<u8>,
    actions: Vec<Action>,
    states: super::states_page::StatesPage,
}

impl Ui {
    pub fn new(cfg: &Config) -> Ui {
        let start = cfg
            .last_dir
            .clone()
            .filter(|d| d.is_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        Ui {
            open: false,
            update: UpdateView::default(),
            capture: None,
            map_capture: None,
            map_shift: false,
            hints_until: Some(std::time::Instant::now() + HINTS_TIME),
            shot_dir: None,
            page: Page::Media,
            browser: FileBrowser::new(start, &MEDIA_EXT),
            prompt: None,
            list_dev: 8,
            pick_for: None,
            actions: Vec::new(),
            states: super::states_page::StatesPage::new(super::states::Store::new(
                super::states::Store::default_dir(),
            )),
        }
    }

    /// The action waiting for a key chord on the keys page.
    pub fn capturing_key(&self) -> Option<super::hotkeys::Hot> {
        self.capture.filter(|c| !c.1 && self.open).map(|c| c.0)
    }

    /// The action waiting for a pad button on the keys page.
    pub fn capturing_pad(&self) -> Option<super::hotkeys::Hot> {
        self.capture.filter(|c| c.1 && self.open).map(|c| c.0)
    }

    /// The keymap target waiting for a PC key on the keys page.
    pub fn capturing_map(&self) -> Option<String> {
        self.map_capture.clone().filter(|_| self.open)
    }

    pub fn capture_done(&mut self) {
        self.capture = None;
        self.map_capture = None;
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.browser.refresh();
        }
    }

    pub fn prompting(&self) -> bool {
        self.prompt.is_some()
    }

    /// Send `cmd`, or first ask about unsaved disks in `devs` (and the cartridge's
    /// flash if `cart`, the tape's recording if `tape`).
    fn guarded(&mut self, st: &Status, devs: &[u8], cart: bool, tape: bool, then: Pending) {
        let dirty: Vec<(u8, Option<PathBuf>)> = devs
            .iter()
            .filter(|&&d| st.drives[(d - 8) as usize].modified)
            .map(|&d| (d, st.drives[(d - 8) as usize].media.clone()))
            .collect();
        let cart = (cart && st.cart_modified).then(|| st.cart_path.clone());
        let tape = st
            .tape
            .as_ref()
            .filter(|t| tape && t.modified)
            .map(|t| t.path.clone());
        if dirty.is_empty() && cart.is_none() && tape.is_none() {
            self.release(then);
        } else {
            self.open = true;
            self.prompt = Some(Prompt {
                devs: dirty,
                cart,
                tape,
                then,
            });
        }
    }

    fn release(&mut self, p: Pending) {
        self.actions.push(match p {
            Pending::Emu(c) => Action::Emu(c),
            Pending::Quit => Action::Quit,
            Pending::Restart => Action::RestartNow,
        });
    }

    fn emu(&mut self, c: Cmd) {
        self.actions.push(Action::Emu(c));
    }

    /// Ask before quitting when disks have unsaved changes.
    pub fn request_quit(&mut self, st: &Status) {
        self.guarded(st, &[8, 9], true, true, Pending::Quit);
    }

    /// Like [`Ui::request_quit`], then start the updated badline.
    pub fn request_restart(&mut self, st: &Status) {
        self.guarded(st, &[8, 9], true, true, Pending::Restart);
    }

    /// Autostart `path` (asks first if it replaces a changed disk in #8).
    /// A zip/7z with exactly one C64 medium becomes that medium (extracted); other
    /// archives open in the Media page's browser (returns `None`). Plain files pass.
    pub fn open_archive(&mut self, path: PathBuf) -> Option<PathBuf> {
        if !crate::archive::is_archive(&path) {
            return Some(path);
        }
        if let Ok([one]) = crate::archive::media(&path, &crate::archive::MEDIA_EXT).as_deref()
            && let Ok(p) = crate::archive::extract(&path, one, &archive_cache())
        {
            return Some(p);
        }
        // Several media, none, or an error (shown in the browser).
        self.browser.cd(path);
        self.page = Page::Media;
        self.pick_for = None;
        self.open = true;
        None
    }

    /// Load a saved state (asks first about changed disks and flash it replaces).
    pub fn request_load_state(&mut self, st: &Status, which: super::states::Which) {
        self.guarded(st, &[8, 9], true, true, Pending::Emu(Cmd::LoadState(which)));
    }

    pub fn request_open(&mut self, st: &Status, path: PathBuf) {
        let Some(path) = self.open_archive(path) else {
            return;
        };
        let devs: &[u8] = if has_ext(&path, &DISK_EXT) { &[8] } else { &[] };
        let cart = has_ext(&path, &["crt"]);
        let tape = has_ext(&path, &["tap"]);
        self.guarded(st, devs, cart, tape, Pending::Emu(Cmd::Open(path)));
    }

    /// Draw everything for one frame; returns the actions taken.
    pub fn show(&mut self, ctx: &egui::Context, cfg: &mut Config, v: &View) -> Vec<Action> {
        if cfg.video.status_line {
            status_line(ctx, cfg, v);
        }
        if self.open {
            let screen = ctx.content_rect();
            ctx.layer_painter(egui::LayerId::background()).rect_filled(
                screen,
                0.0,
                Color32::from_rgba_unmultiplied(8, 8, 16, 110),
            );
            self.overlay(ctx, cfg, v);
        } else if let Some(pos) = ctx.input(|i| i.pointer.hover_pos())
            && pos.y < 36.0
        {
            // Mouse at the top edge: a handle that opens the overlay.
            egui::Area::new(egui::Id::unique("handle"))
                .anchor(Align2::CENTER_TOP, [0.0, 6.0])
                .show(ctx, |ui| {
                    let b = egui::Button::new(px("Menu  ·  F12", 14.0))
                        .fill(Color32::from_rgba_unmultiplied(16, 16, 26, 220));
                    if ui.add(b).clicked() {
                        self.toggle();
                    }
                });
        }
        if self.open {
            self.hints_until = None;
        } else if cfg.video.osd {
            osd(ctx, v);
        }
        if !v.telemetry.is_empty() && !v.setup {
            telemetry_box(ctx, v.telemetry);
        }
        self.start_hints(ctx, cfg, v);
        self.prompt_window(ctx);
        std::mem::take(&mut self.actions)
    }

    /// Traffic lights with advice (Machine page and the start card).
    /// Hotkeys: one row per action with its key chords and pad button, each
    /// rebindable (click, then press the key / button; Esc cancels).
    fn keys_page(&mut self, ui: &mut egui::Ui, cfg: &mut Config) {
        use super::hotkeys::Hot;
        heading(
            ui,
            "Hotkeys",
            "click a binding, then press the new key or pad button",
        );
        let mut changed = false;
        if ui
            .checkbox(&mut cfg.ui.start_hints, "Show the hotkeys at start")
            .changed()
        {
            changed = true;
        }
        egui::Grid::new("hotkeys")
            .num_columns(4)
            .spacing([10.0, 3.0])
            .striped(true)
            .show(ui, |ui| {
                for h in Hot::ALL {
                    ui.label(RichText::new(h.label()).color(MUTED));
                    let keys = cfg.hotkeys.chords(h).join(" / ");
                    let cap = self.capture;
                    let waiting = |pad| cap == Some((h, pad));
                    let kt = if waiting(false) {
                        "press a key…".to_string()
                    } else if keys.is_empty() {
                        "–".to_string()
                    } else {
                        keys
                    };
                    if ui
                        .add(egui::Button::selectable(
                            waiting(false),
                            RichText::new(kt).monospace(),
                        ))
                        .on_hover_text("click, then press the new chord (Esc cancels)")
                        .clicked()
                    {
                        self.capture = Some((h, false));
                        self.map_capture = None;
                    }
                    let pb = cfg.hotkeys.pad_button(h);
                    let pt = if waiting(true) {
                        "press a button…".to_string()
                    } else if pb.is_empty() {
                        "pad –".to_string()
                    } else {
                        format!("pad {pb}")
                    };
                    if ui
                        .add(egui::Button::selectable(
                            waiting(true),
                            RichText::new(pt).monospace(),
                        ))
                        .on_hover_text("click, then press a gamepad button")
                        .clicked()
                    {
                        self.capture = Some((h, true));
                        self.map_capture = None;
                    }
                    if ui.small_button("×").on_hover_text("unbind").clicked() {
                        cfg.hotkeys.set_chords(h, Vec::new());
                        cfg.hotkeys.set_pad(h, String::new());
                        self.capture = None;
                        changed = true;
                    }
                    ui.end_row();
                }
            });
        ui.horizontal(|ui| {
            if ui.button("Defaults").clicked() {
                cfg.hotkeys.reset();
                self.capture = None;
                changed = true;
            }
            if self.capture.is_some() && ui.button("Cancel").clicked() {
                self.capture = None;
            }
        });
        if changed {
            self.actions.push(Action::Config);
        }
        ui.add_space(10.0);
        self.keymap_editor(ui, cfg);
        keys_page_rest(ui, cfg);
    }

    /// Keymap overrides of the current keyboard mode (#16): click a C64 key, press
    /// the PC key that should type it.
    fn keymap_editor(&mut self, ui: &mut egui::Ui, cfg: &mut Config) {
        use super::keymap::{C64_LAYOUT, parse_target};
        let mode = cfg.input.keyboard;
        heading(
            ui,
            "Keyboard mapping",
            &format!(
                "{} keyboard – click a C64 key, then press the PC key for it (Esc cancels)",
                mode.label()
            ),
        );
        let map = cfg.keymap.get(mode).clone();
        // C64 keys some override points at (highlighted).
        let used: Vec<String> = map
            .values()
            .map(|v| {
                v.to_ascii_uppercase()
                    .trim_start_matches("SHIFT+")
                    .to_string()
            })
            .collect();
        // Widest row: 15 keys + F-key (16.5 units) in the page column.
        // (The page sits in a scroll area wider than its clip – measure the clip.)
        let avail = (ui.clip_rect().right() - ui.cursor().left() - 6.0).min(ui.available_width());
        let unit = ((avail - 34.0) / 16.5).clamp(18.0, 30.0);
        ui.spacing_mut().button_padding = Vec2::new(1.0, 1.0);
        for row in C64_LAYOUT {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if row.len() == 1 {
                    // Space bar under the letters.
                    ui.add_space(unit * 3.0);
                }
                for &(name, label, w) in *row {
                    let target = if self.map_shift && name != "RESTORE" {
                        format!("SHIFT+{name}")
                    } else {
                        name.to_string()
                    };
                    let waiting = self.map_capture.as_deref() == Some(target.as_str());
                    let mut text = RichText::new(label).size(11.0);
                    if used.iter().any(|u| u == name) {
                        text = text.color(ACCENT);
                    }
                    let b = egui::Button::new(text)
                        .selected(waiting)
                        .stroke(Stroke::new(1.0, MUTED.gamma_multiply(0.5)));
                    if ui
                        .add_sized([unit * w - 2.0, 22.0], b)
                        .on_hover_text(format!("{target}: click, then press a PC key"))
                        .clicked()
                    {
                        self.capture = None;
                        self.map_capture = Some(target);
                    }
                }
            });
        }
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.map_shift, "with SHIFT");
            let waiting = self.map_capture.as_deref() == Some("NONE");
            if ui
                .add(egui::Button::selectable(waiting, "Disable a PC key…"))
                .clicked()
            {
                self.map_capture = Some("NONE".into());
            }
            if self.map_capture.is_some() {
                ui.label(RichText::new("press a PC key…").color(WARN));
                if ui.button("Cancel").clicked() {
                    self.map_capture = None;
                }
            }
            if !map.is_empty() && ui.button("Reset to default").clicked() {
                cfg.keymap.get_mut(mode).clear();
                changed = true;
            }
        });
        if !map.is_empty() {
            egui::Grid::new("keymap").striped(true).show(ui, |ui| {
                for (pc, target) in &map {
                    ui.label(RichText::new(pc).monospace());
                    let ok = parse_target(target).is_some()
                        && super::keymap::pc_key_by_name(pc).is_some();
                    let shown = if target.eq_ignore_ascii_case("none") {
                        "(nothing)".to_string()
                    } else {
                        format!("→ {target}")
                    };
                    ui.label(if ok {
                        RichText::new(shown)
                    } else {
                        RichText::new(format!("{shown} (not understood, ignored)")).color(WARN)
                    });
                    if ui.small_button("×").on_hover_text("remove").clicked() {
                        cfg.keymap.get_mut(mode).remove(pc);
                        changed = true;
                    }
                    ui.end_row();
                }
            });
        } else {
            ui.label(RichText::new("No overrides – the mode's own map applies").color(MUTED));
        }
        if changed {
            self.actions.push(Action::Config);
        }
    }

    fn system_check(&mut self, ui: &mut egui::Ui, v: &View) {
        use super::syscheck::Level;
        egui::Grid::new(ui.next_auto_id())
            .num_columns(3)
            .spacing([10.0, 4.0])
            .show(ui, |ui| {
                for c in v.checks {
                    let color = match c.level {
                        Level::Ok => Color32::from_rgb(0x4C, 0xD9, 0x64),
                        Level::Warn => WARN,
                        Level::Bad => LED_RED,
                    };
                    led_color(ui, color, 9.0);
                    ui.label(RichText::new(c.what).color(Color32::WHITE));
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&c.detail).color(MUTED));
                        if let Some(a) = c.advice {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(format!("→ {a}")).color(color).small());
                                if c.fetch_roms && ui.small_button("Download ROMs").clicked() {
                                    self.actions.push(Action::FetchRoms);
                                }
                            });
                        }
                    });
                    ui.end_row();
                }
            });
    }

    /// The card shown after start: system-check problems (always) and the hotkeys
    /// (opt-out in the card and on the keys page).
    fn start_hints(&mut self, ctx: &egui::Context, cfg: &mut Config, v: &View) {
        let Some(until) = self.hints_until else {
            return;
        };
        if v.setup {
            // The setup owns the bottom of the window.
            return;
        }
        if std::time::Instant::now() >= until {
            self.hints_until = None;
            return;
        }
        let issues = v
            .checks
            .iter()
            .any(|c| c.level != super::syscheck::Level::Ok);
        if !cfg.ui.start_hints && !issues {
            return;
        }
        let bottom = if cfg.video.status_line {
            ctx.content_rect().max.y - v.picture.max.y + STATUS_H
        } else {
            0.0
        } + 12.0;
        let mut close = false;
        egui::Area::new(egui::Id::unique("start-hints"))
            .anchor(Align2::RIGHT_BOTTOM, [-12.0, -bottom])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(PANEL)
                    .corner_radius(10.0)
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        if issues {
                            ui.set_max_width(460.0);
                            ui.label(px("System check", 15.0).color(Color32::WHITE));
                            ui.add_space(4.0);
                            let only = super::syscheck::Check::clone;
                            let bad: Vec<_> = v
                                .checks
                                .iter()
                                .filter(|c| c.level != super::syscheck::Level::Ok)
                                .map(only)
                                .collect();
                            let sub = View { checks: &bad, ..*v };
                            self.system_check(ui, &sub);
                            ui.add_space(8.0);
                        }
                        if cfg.ui.start_hints {
                            ui.label(px("Hotkeys", 15.0).color(Color32::WHITE));
                            ui.add_space(4.0);
                            use super::hotkeys::Hot;
                            let rows: Vec<(String, &str)> = [
                                Hot::Menu,
                                Hot::Warp,
                                Hot::Fullscreen,
                                Hot::SwapPorts,
                                Hot::Reset,
                                Hot::Paste,
                                Hot::Pause,
                            ]
                            .into_iter()
                            .filter_map(|h| {
                                let k = cfg.hotkeys.chords(h).join(" / ");
                                (!k.is_empty()).then_some((k, h.label()))
                            })
                            .collect();
                            let rows: Vec<(&str, &str)> =
                                rows.iter().map(|(k, l)| (k.as_str(), *l)).collect();
                            table(ui, "start-hot", &rows);
                            ui.add_space(6.0);
                        }
                        ui.horizontal(|ui| {
                            if ui
                                .checkbox(&mut cfg.ui.start_hints, "Show hotkeys at start")
                                .changed()
                            {
                                self.actions.push(Action::Config);
                            }
                            if ui.small_button("OK").clicked() {
                                close = true;
                            }
                        });
                    });
            });
        if close {
            self.hints_until = None;
        }
    }

    fn prompt_window(&mut self, ctx: &egui::Context) {
        let Some(p) = &self.prompt else {
            return;
        };
        let mut choice = None;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("writeback")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.label(px("Unsaved changes", 18.0));
            ui.add_space(4.0);
            let name = |path: &Option<PathBuf>| {
                path.as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "(no file)".into())
            };
            for (dev, path) in &p.devs {
                ui.label(format!("Drive {dev}: {}", name(path)));
            }
            if let Some(path) = &p.cart {
                ui.label(format!("Cartridge flash: {}", name(path)));
            }
            if let Some(path) = &p.tape {
                ui.label(format!("Tape recording: {}", name(path)));
            }
            ui.label(
                RichText::new(
                    "Save writes the files back (a D64 that is no longer clean becomes a G64 \
                     next to it; the cartridge's flash goes into its CRT, a recording into \
                     its TAP).",
                )
                .color(MUTED)
                .small(),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let can_save = p.devs.iter().all(|(_, p)| p.is_some())
                    && p.cart.as_ref().is_none_or(|c| c.is_some())
                    && p.tape.as_ref().is_none_or(|t| t.is_some());
                if ui
                    .add_enabled(can_save, egui::Button::new(px("Save", 15.0)).fill(LBLUE))
                    .clicked()
                {
                    choice = Some(true);
                }
                if ui.button(px("Discard", 15.0)).clicked() {
                    choice = Some(false);
                }
                if ui.button(px("Cancel", 15.0)).clicked() {
                    cancel = true;
                }
            });
        });
        if cancel {
            self.prompt = None;
        }
        if let Some(save) = choice
            && let Some(p) = self.prompt.take()
        {
            for (dev, _) in &p.devs {
                self.emu(if save {
                    Cmd::Save(*dev)
                } else {
                    Cmd::Discard(*dev)
                });
            }
            if p.cart.is_some() {
                self.emu(if save {
                    Cmd::SaveCart
                } else {
                    Cmd::DiscardCart
                });
            }
            if p.tape.is_some() {
                self.emu(if save {
                    Cmd::SaveTape
                } else {
                    Cmd::DiscardTape
                });
            }
            self.release(p.then);
        }
    }

    fn overlay(&mut self, ctx: &egui::Context, cfg: &mut Config, v: &View) {
        let screen = ctx.content_rect();
        let bottom = if cfg.video.status_line {
            STATUS_H + 12.0
        } else {
            16.0
        };
        let rect = egui::Rect::from_min_max(
            screen.min + Vec2::new(24.0, 20.0),
            screen.max - Vec2::new(24.0, bottom),
        );
        egui::Area::new(egui::Id::unique("overlay"))
            .fixed_pos(rect.min)
            .order(egui::Order::Middle)
            .constrain(false)
            .show(ctx, |ui| {
                // Columns at fixed rectangles: content that wants more room is
                // clipped instead of pushing the overlay off the window.
                let (frame_rect, _) = ui.allocate_exact_size(rect.size(), egui::Sense::hover());
                ui.painter().rect(
                    frame_rect,
                    14.0,
                    PANEL,
                    Stroke::new(1.0, Color32::from_white_alpha(20)),
                    egui::StrokeKind::Inside,
                );
                let side = if rect.width() > 900.0 { 250.0 } else { 0.0 };
                let (x0, y0, h) = (frame_rect.min.x, frame_rect.min.y, frame_rect.height());
                let col =
                    |x: f32, w: f32| egui::Rect::from_min_size(egui::pos2(x, y0), Vec2::new(w, h));
                let nav = col(x0, 168.0);
                let main = col(x0 + 168.0, rect.width() - 168.0 - side);
                let side_r = col(main.max.x, side);
                let builder = |r: egui::Rect| {
                    egui::UiBuilder::new()
                        .max_rect(r)
                        .layout(Layout::top_down(Align::Min))
                };
                ui.scope_builder(builder(nav), |ui| {
                    ui.set_clip_rect(nav);
                    self.nav(ui, cfg, v)
                });
                ui.scope_builder(builder(main.shrink(14.0)), |ui| {
                    ui.set_clip_rect(main.shrink(4.0));
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| self.page(ui, cfg, v));
                });
                if side > 0.0 {
                    ui.scope_builder(builder(side_r), |ui| {
                        ui.set_clip_rect(side_r);
                        self.side(ui, cfg, v)
                    });
                }
            });
    }

    fn nav(&mut self, ui: &mut egui::Ui, cfg: &Config, v: &View) {
        Frame::new()
            .fill(Color32::from_black_alpha(60))
            .corner_radius(CornerRadius {
                nw: 14,
                sw: 14,
                ne: 0,
                se: 0,
            })
            .inner_margin(Margin::symmetric(8, 14))
            .show(ui, |ui| {
                ui.set_width(152.0);
                ui.set_min_height(ui.available_height());
                ui.label(px("BADLINE", 20.0).color(Color32::WHITE));
                ui.label(
                    RichText::new(format!(
                        "{} · {}",
                        v.status.model.preset_label(),
                        cfg.machine.sid
                    ))
                    .size(10.0)
                    .color(MUTED),
                );
                ui.add_space(10.0);
                for (page, name) in Page::NAV {
                    self.nav_item(ui, page, name);
                }
                for name in ["Debugger", "Archives"] {
                    ui.add_enabled(
                        false,
                        egui::Button::new(px(name, 15.0))
                            .frame(false)
                            .min_size(Vec2::new(152.0, 26.0)),
                    );
                }
                ui.add_space(12.0);
                self.nav_item(ui, Page::Keys, "Keys & help");
            });
    }

    fn nav_item(&mut self, ui: &mut egui::Ui, page: Page, name: &str) {
        let on = self.page == page;
        let mut b = egui::Button::new(px(name, 15.0).color(if on {
            Color32::WHITE
        } else {
            Color32::from_rgb(0xAA, 0xAA, 0xBB)
        }))
        .min_size(Vec2::new(152.0, 26.0))
        .corner_radius(7);
        b = if on { b.fill(LBLUE) } else { b.frame(false) };
        if ui.add(b).clicked() {
            self.page = page;
            if page == Page::Media {
                self.pick_for = None;
                self.browser.refresh();
            }
            if page == Page::Drives {
                self.emu(Cmd::List(self.list_dev));
            }
            if page == Page::States {
                self.states.invalidate();
            }
        }
    }

    fn page(&mut self, ui: &mut egui::Ui, cfg: &mut Config, v: &View) {
        match self.page {
            Page::Media => self.media_page(ui, cfg, v),
            Page::Drives => self.drives_page(ui, cfg, v),
            Page::Machine => self.machine_page(ui, cfg, v),
            Page::Input => self.input_page(ui, cfg, v),
            Page::Video => self.video_page(ui, cfg, v),
            Page::Audio => self.audio_page(ui, cfg, v),
            Page::States => {
                // Export goes to the folder the Media page's browser shows.
                let b = &self.browser.dir;
                let dir = if b.is_dir() {
                    b.clone()
                } else {
                    b.parent().map(Path::to_path_buf).unwrap_or_default()
                };
                for a in self.states.show(ui, v.status.states_gen, &dir) {
                    match a {
                        super::states_page::PageAction::Load(id) => {
                            self.request_load_state(v.status, super::states::Which::Id(id));
                            if self.prompt.is_none() {
                                self.open = false;
                            }
                        }
                    }
                }
            }
            Page::Keys => self.keys_page(ui, cfg),
        }
    }

    fn media_page(&mut self, ui: &mut egui::Ui, cfg: &mut Config, v: &View) {
        let st = v.status;
        match self.pick_for {
            Some(dev) => heading(
                ui,
                &format!("Insert into drive {dev}"),
                "double-click picks",
            ),
            None => heading(
                ui,
                "Open",
                "double-click autostarts · drag & drop works anywhere",
            ),
        }
        let dirs = self
            .pick_for
            .is_some_and(|d| st.drives[(d - 8) as usize].mode == DriveMode::Virtual);
        self.browser.dirs_pickable = dirs;
        let picked = self.browser.show(ui, 300.0);
        let sel = self.browser.selected_path();
        ui.horizontal(|ui| {
            let file_sel = sel.as_ref().filter(|p| p.is_file());
            if let Some(dev) = self.pick_for {
                let ok = sel.as_ref().is_some_and(|p| p.is_file() || dirs);
                if ui.add_enabled(ok, primary("Insert")).clicked()
                    && let Some(p) = sel.clone()
                {
                    self.insert(st, cfg, dev, p);
                }
                if ui.button(px("Cancel", 14.0)).clicked() {
                    self.pick_for = None;
                    self.page = Page::Drives;
                }
            } else {
                if ui
                    .add_enabled(file_sel.is_some(), primary("Autostart"))
                    .clicked()
                    && let Some(p) = file_sel.cloned()
                {
                    self.autostart(st, cfg, p);
                }
                if ui
                    .add_enabled(
                        file_sel.is_some_and(|p| has_ext(p, &["tap"])),
                        egui::Button::new(px("Insert tape", 14.0)),
                    )
                    .clicked()
                    && let Some(p) = file_sel.cloned()
                {
                    cfg.add_recent(&p);
                    self.actions.push(Action::Config);
                    self.guarded(st, &[], false, true, Pending::Emu(Cmd::InsertTape(p)));
                    self.page = Page::Drives;
                }
                for dev in [8u8, 9] {
                    let ok = file_sel.is_some_and(|p| has_ext(p, &DISK_EXT))
                        && st.drives[(dev - 8) as usize].mode != DriveMode::Off;
                    if ui
                        .add_enabled(ok, egui::Button::new(px(format!("Insert #{dev}"), 14.0)))
                        .clicked()
                        && let Some(p) = file_sel.cloned()
                    {
                        self.insert(st, cfg, dev, p);
                    }
                }
            }
        });
        if let Some(p) = picked {
            match self.pick_for {
                Some(dev) => self.insert(st, cfg, dev, p),
                None => self.autostart(st, cfg, p),
            }
        }
        if self.pick_for.is_none() {
            self.cart_and_t64(ui, st);
        }
        if self.pick_for.is_none() && !cfg.recent.is_empty() {
            ui.add_space(10.0);
            heading(ui, "Recent", "click autostarts");
            let mut open = None;
            egui::Grid::new("recent").striped(true).show(ui, |ui| {
                for p in cfg.recent.clone() {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                    if ui
                        .add(egui::Button::new(name.unwrap_or_default()).frame(false))
                        .clicked()
                    {
                        open = Some(p.clone());
                    }
                    let ext = p
                        .extension()
                        .map(|e| e.to_string_lossy().to_ascii_uppercase())
                        .unwrap_or_default();
                    ui.label(RichText::new(ext).monospace().color(MUTED));
                    let dir = p
                        .parent()
                        .and_then(|d| d.file_name())
                        .map(|d| format!("{}/", d.to_string_lossy()))
                        .unwrap_or_default();
                    ui.label(RichText::new(dir).monospace().color(MUTED));
                    ui.end_row();
                }
            });
            if let Some(p) = open {
                self.autostart(st, cfg, p);
            }
        }
    }

    /// Plugged cartridge (eject) and the entries of the last T64 (pick one).
    fn cart_and_t64(&mut self, ui: &mut egui::Ui, st: &Status) {
        if let Some((name, kind)) = &st.cart {
            ui.add_space(10.0);
            heading(ui, "Cartridge", kind);
            ui.horizontal(|ui| {
                ui.label(RichText::new(name).monospace());
                if st.cart_modified {
                    ui.label(RichText::new("flash modified").color(MUTED));
                    if st.cart_path.is_some() && ui.button(px("Save", 14.0)).clicked() {
                        self.emu(Cmd::SaveCart);
                    }
                }
                if ui.button(px("Eject (power cycle)", 14.0)).clicked() {
                    self.guarded(st, &[], true, false, Pending::Emu(Cmd::EjectCart));
                }
            });
        }
        if let Some((path, names)) = &st.t64
            && names.len() > 1
        {
            ui.add_space(10.0);
            let file = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            heading(ui, "T64 entries", &format!("{file} · click autostarts"));
            let mut pick = None;
            egui::Grid::new("t64").striped(true).show(ui, |ui| {
                for (i, n) in names.iter().enumerate() {
                    ui.label(RichText::new(format!("{}", i + 1)).monospace().color(MUTED));
                    if ui
                        .add(egui::Button::new(RichText::new(n).monospace()).frame(false))
                        .clicked()
                    {
                        pick = Some(i);
                    }
                    ui.end_row();
                }
            });
            if let Some(i) = pick {
                let p = path.clone();
                self.guarded(st, &[8, 9], false, false, Pending::Emu(Cmd::OpenT64(p, i)));
            }
        }
    }

    fn autostart(&mut self, st: &Status, cfg: &mut Config, p: PathBuf) {
        cfg.add_recent(&p);
        self.actions.push(Action::Config);
        self.request_open(st, p);
        self.open = self.prompt.is_some();
    }

    fn insert(&mut self, st: &Status, cfg: &mut Config, dev: u8, p: PathBuf) {
        if p.is_file() {
            cfg.add_recent(&p);
            self.actions.push(Action::Config);
        }
        self.pick_for = None;
        self.page = Page::Drives;
        self.list_dev = dev;
        self.guarded(st, &[dev], false, false, Pending::Emu(Cmd::Insert(dev, p)));
    }

    fn drives_page(&mut self, ui: &mut egui::Ui, cfg: &mut Config, v: &View) {
        let st = v.status;
        heading(
            ui,
            "Drives",
            if st.dos_rom {
                "true 1541 emulated · realistic mechanics"
            } else {
                "no 1541 DOS ROM – virtual drives only"
            },
        );
        ui.columns(2, |cols| {
            for (i, ui) in cols.iter_mut().enumerate() {
                self.drive_card(ui, cfg, st, 8 + i as u8);
            }
        });
        ui.add_space(10.0);
        self.datasette(ui, cfg, st);
        ui.add_space(10.0);
        let d = &st.drives[(self.list_dev - 8) as usize];
        let sub = match d.listing.as_ref().and_then(|l| l.free) {
            Some(f) => format!(
                "double-click = LOAD\"…\",{},1 + RUN · {f} blocks free",
                self.list_dev
            ),
            None => format!("double-click = LOAD\"…\",{},1 + RUN", self.list_dev),
        };
        ui.horizontal(|ui| {
            ui.label(px(format!("Contents #{}", self.list_dev), 15.0).color(Color32::WHITE));
            for dev in [8u8, 9] {
                if dev != self.list_dev && ui.small_button(format!("#{dev}")).clicked() {
                    self.list_dev = dev;
                    self.emu(Cmd::List(dev));
                }
            }
            if ui.small_button("Refresh").clicked() {
                self.emu(Cmd::List(self.list_dev));
            }
            ui.label(RichText::new(sub).color(MUTED).small());
        });
        match &d.listing {
            None => {
                ui.label(RichText::new("—").color(MUTED));
            }
            Some(l) if l.note.is_some() => {
                ui.label(RichText::new(l.note.clone().unwrap_or_default()).color(MUTED));
            }
            Some(l) => {
                ui.label(RichText::new(&l.title).monospace().color(ACCENT));
                let mut load = None;
                egui::Grid::new("dir")
                    .striped(true)
                    .num_columns(3)
                    .show(ui, |ui| {
                        for e in &l.entries {
                            ui.label(RichText::new(e.blocks.to_string()).monospace());
                            let r = ui.add(
                                egui::Label::new(
                                    RichText::new(format!("\"{}\"", e.name)).monospace(),
                                )
                                .sense(egui::Sense::click()),
                            );
                            if r.double_clicked() {
                                load = Some(e.raw.clone());
                            }
                            ui.label(RichText::new(&e.kind).monospace().color(MUTED));
                            ui.end_row();
                        }
                    });
                if let Some(name) = load {
                    self.emu(Cmd::LoadFile(self.list_dev, name));
                    self.open = false;
                }
            }
        }
    }

    /// Datasette: transport keys, counter, blank tape, save, eject.
    fn datasette(&mut self, ui: &mut egui::Ui, cfg: &Config, st: &Status) {
        let sub = "Ctrl+F9 play · Ctrl+F10 stop";
        heading(ui, "Datasette", sub);
        let Some(t) = &st.tape else {
            ui.horizontal(|ui| {
                ui.label(RichText::new("no tape").color(MUTED));
                if ui.button(px("Insert…", 14.0)).clicked() {
                    self.page = Page::Media;
                }
                if ui.button(px("Blank tape", 14.0)).clicked() {
                    self.emu(Cmd::BlankTape(blank_tape_path(cfg)));
                }
            });
            return;
        };
        ui.horizontal(|ui| {
            led(ui, t.motor as u8 as f32, 8.0);
            let name = t
                .path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "tape".into());
            ui.label(RichText::new(name).monospace());
            ui.label(
                RichText::new(format!(
                    "{:03} · {} / {}",
                    t.counter,
                    mmss(t.seconds),
                    mmss(t.length)
                ))
                .monospace()
                .color(MUTED),
            );
            if t.modified {
                ui.label(RichText::new("recorded").color(WARN));
            }
        });
        ui.horizontal(|ui| {
            for (key, label) in [
                (TapeKey::Rewind, "REW"),
                (TapeKey::Play, "PLAY"),
                (TapeKey::FastForward, "F.FWD"),
                (TapeKey::Record, "REC"),
                (TapeKey::Stop, "STOP"),
            ] {
                let on = t.button == key && key != TapeKey::Stop;
                if ui
                    .add(egui::Button::new(px(label, 14.0)).selected(on))
                    .clicked()
                {
                    self.emu(Cmd::TapeKey(key));
                }
            }
            if ui.button(px("To start", 14.0)).clicked() {
                self.emu(Cmd::TapeRewindStart);
            }
            if t.modified && t.path.is_some() && ui.button(px("Save", 14.0)).clicked() {
                self.emu(Cmd::SaveTape);
            }
            if ui.button(px("Eject", 14.0)).clicked() {
                self.emu(Cmd::EjectTape);
            }
        });
    }

    fn drive_card(&mut self, ui: &mut egui::Ui, cfg: &mut Config, st: &Status, dev: u8) {
        let d = &st.drives[(dev - 8) as usize];
        Frame::new()
            .fill(Color32::from_white_alpha(10))
            .stroke(Stroke::new(1.0, Color32::from_white_alpha(18)))
            .corner_radius(10)
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    led(ui, d.led, 10.0);
                    let kind = match d.mode {
                        DriveMode::Off => "off",
                        DriveMode::True1541 => "1541-II",
                        DriveMode::Virtual => "virtual",
                    };
                    ui.label(px(format!("#{dev} · {kind}"), 15.0).color(Color32::WHITE));
                    if d.modified {
                        pill(ui, "changed", WARN);
                    }
                    if d.write_protect {
                        pill(ui, "protected", ACCENT);
                    }
                });
                ui.horizontal(|ui| {
                    for mode in DriveMode::ALL {
                        let enabled = mode != DriveMode::True1541 || st.dos_rom;
                        let r = ui.add_enabled(
                            enabled,
                            egui::Button::selectable(d.mode == mode, mode.label()),
                        );
                        if r.clicked() && d.mode != mode {
                            cfg.drives.set_mode(dev, mode);
                            self.actions.push(Action::Config);
                            self.guarded(
                                st,
                                &[dev],
                                false,
                                false,
                                Pending::Emu(Cmd::SetDrive(dev, mode)),
                            );
                        }
                    }
                });
                if d.mode == DriveMode::Off {
                    return;
                }
                let media = d
                    .media
                    .as_deref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| if d.has_disk { "(disk)" } else { "no disk" }.into());
                Frame::new()
                    .fill(Color32::from_black_alpha(70))
                    .corner_radius(6)
                    .inner_margin(Margin::symmetric(7, 4))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(media).monospace()).truncate());
                    });
                egui::Grid::new(("drive", dev))
                    .num_columns(4)
                    .spacing([10.0, 4.0])
                    .show(ui, |ui| {
                        if let Some((desc, status)) = &d.vdrive {
                            kv(ui, "Status", status);
                            kv(ui, "Traps", if d.traps { "on" } else { "off" });
                            ui.end_row();
                            ui.label(RichText::new("Storage").color(MUTED));
                            ui.label(RichText::new(desc).monospace().small());
                            ui.end_row();
                        } else {
                            kv(ui, "Track", &format!("{:.1}", d.track()));
                            kv(
                                ui,
                                "Motor",
                                &if d.motor {
                                    format!("on · {:.1} rpm", d.rpm)
                                } else {
                                    "off".into()
                                },
                            );
                            ui.end_row();
                            kv(ui, "LED", &format!("{:.0} %", d.led * 100.0));
                            kv(ui, "Protect", if d.write_protect { "on" } else { "off" });
                            ui.end_row();
                        }
                    });
                ui.horizontal_wrapped(|ui| {
                    if ui.add(primary("Insert…")).clicked() {
                        self.pick_for = Some(dev);
                        self.page = Page::Media;
                        self.browser.dirs_pickable = d.mode == DriveMode::Virtual;
                        self.browser.refresh();
                    }
                    let saveable = d.has_disk && d.media.as_ref().is_some_and(|p| p.is_file());
                    if ui
                        .add_enabled(saveable && d.modified, egui::Button::new(px("Save", 14.0)))
                        .clicked()
                    {
                        self.emu(Cmd::Save(dev));
                    }
                    if ui
                        .add_enabled(d.has_disk, egui::Button::new(px("Eject", 14.0)))
                        .clicked()
                    {
                        self.guarded(st, &[dev], false, false, Pending::Emu(Cmd::Eject(dev)));
                    }
                    let can_protect = d.has_disk && d.media.as_ref().is_none_or(|p| p.is_file());
                    if ui
                        .add_enabled(
                            can_protect,
                            egui::Button::selectable(d.write_protect, px("Protect", 14.0)),
                        )
                        .clicked()
                    {
                        self.emu(Cmd::WriteProtect(dev, !d.write_protect));
                    }
                    if d.mode == DriveMode::Virtual
                        && ui
                            .add(egui::Button::selectable(d.traps, px("Traps", 14.0)))
                            .on_hover_text("KERNAL LOAD/SAVE traps (fast, bypass the bus)")
                            .clicked()
                    {
                        cfg.drives.traps = !d.traps;
                        self.actions.push(Action::Config);
                        self.emu(Cmd::Traps(!d.traps));
                    }
                });
            });
    }

    fn machine_page(&mut self, ui: &mut egui::Ui, cfg: &mut Config, v: &View) {
        let running = v.status.model;
        let sub = format!(
            "{} · 6510 · VIC-II {} · CIA 6526",
            running.preset_label(),
            running.name()
        );
        heading(ui, "Machine", &sub);
        self.system_check(ui, v);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.add(primary("Reset")).on_hover_text("Ctrl+F12").clicked() {
                self.emu(Cmd::Reset);
                self.open = false;
            }
            if ui
                .button(px("Power cycle", 14.0))
                .on_hover_text("Ctrl+Shift+F12 · disks stay in the drives")
                .clicked()
            {
                self.emu(Cmd::HardReset);
                self.open = false;
            }
            if ui
                .add(egui::Button::selectable(v.warp, px("Warp", 14.0)))
                .on_hover_text("F10 · unthrottled, sound muted")
                .clicked()
            {
                self.emu(Cmd::Warp(!v.warp));
            }
            if ui
                .add(egui::Button::selectable(v.paused, px("Pause", 14.0)))
                .on_hover_text("Pause key or Alt+P (rebindable on the keys page)")
                .clicked()
            {
                self.emu(Cmd::Pause(!v.paused));
            }
        });
        ui.add_space(10.0);
        heading(
            ui,
            "States",
            "Alt+S saves, Alt+L / Alt+1..9 load (newest first)",
        );
        ui.horizontal(|ui| {
            if ui.button(px("Save state", 14.0)).clicked() {
                self.emu(Cmd::SaveState);
            }
            if ui.button(px("Load newest", 14.0)).clicked() {
                self.request_load_state(v.status, super::states::Which::Nth(1));
            }
        });
        if ui
            .checkbox(
                &mut cfg.machine.resume,
                "Continue where I left off (save on quit, resume at the next start)",
            )
            .changed()
        {
            self.emu(Cmd::Resume(cfg.machine.resume));
            self.actions.push(Action::Config);
        }
        if ui
            .checkbox(
                &mut cfg.machine.auto_warp,
                "Auto-warp while loading (disk or tape, calm picture)",
            )
            .on_hover_text(
                "Warps while the serial bus or the datasette is busy and the picture \
                 hardly changes. Back to 100 % when the load ends, the picture comes \
                 alive, BASIC waits for input or you press a key or the joystick.",
            )
            .changed()
        {
            self.emu(Cmd::AutoWarp(cfg.machine.auto_warp));
            self.actions.push(Action::Config);
        }
        ui.horizontal(|ui| {
            ui.label("Run-ahead:");
            const HELP: &str = "Shows the picture this many frames ahead of the machine, so \
                 games that react a frame or two late feel immediate. Costs one extra frame \
                 of emulation per step; off in warp and while loading. Too much run-ahead \
                 makes the picture skip on input.";
            // 5 = auto (the measured level is shown next to it).
            let mut sel = if cfg.machine.run_ahead_auto {
                5
            } else {
                cfg.machine.run_ahead.min(4)
            };
            let auto_text = if cfg.machine.run_ahead_auto {
                format!("auto ({})", v.status.run_ahead)
            } else {
                "auto".to_string()
            };
            let mut changed = ui
                .radio_value(&mut sel, 0, "off")
                .on_hover_text(HELP)
                .changed();
            changed |= ui
                .radio_value(&mut sel, 5, auto_text)
                .on_hover_text(
                    "Measures how many frames the running program takes to react to \
                     the joystick or keyboard at its first inputs and uses that – \
                     remembered per program.",
                )
                .changed();
            for (n, text) in [(1, "1"), (2, "2"), (3, "3"), (4, "4")] {
                changed |= ui
                    .radio_value(&mut sel, n, text)
                    .on_hover_text(HELP)
                    .changed();
            }
            if changed {
                cfg.machine.run_ahead_auto = sel == 5;
                if sel != 5 {
                    cfg.machine.run_ahead = sel;
                }
                self.emu(Cmd::RunAhead(cfg.machine.run_ahead_mode()));
                self.actions.push(Action::Config);
            }
            ui.label("frames");
        });
        ui.horizontal(|ui| {
            let mut changed = ui
                .checkbox(&mut cfg.machine.rewind, "Rewind (hold Alt+←)")
                .on_hover_text(
                    "Keeps a copy of the machine five times a second; hold the rewind \
                     key to step back, release it to continue from there.",
                )
                .changed();
            ui.add_enabled_ui(cfg.machine.rewind, |ui| {
                changed |= ui
                    .add(egui::Slider::new(&mut cfg.machine.rewind_secs, 5..=300).suffix(" s"))
                    .changed();
            });
            if changed {
                self.emu(Cmd::RewindBuffer(cfg.machine.rewind_seconds()));
                self.actions.push(Action::Config);
            }
        });
        ui.add_space(10.0);
        heading(ui, "SID", "takes effect at the next power cycle");
        let mut model = cfg.machine.sid_model();
        let mut changed = false;
        for (m, text) in [
            (SidModel::Mos6581, "6581 – original C64"),
            (SidModel::Mos8580, "8580 – C64C / C64 II"),
        ] {
            changed |= ui.radio_value(&mut model, m, text).changed();
        }
        if changed {
            cfg.machine.sid = model.name().into();
            self.emu(Cmd::Sid(model));
            self.actions.push(Action::Config);
        }
        ui.add_space(8.0);
        ui.label(
            RichText::new(
                "SID: digital part with combined waveforms measured on real chips; filter \
                 and output stage of the 6581 and the 8580 measured on real chips.",
            )
            .color(MUTED),
        );
        ui.add_space(10.0);
        heading(
            ui,
            "Machine preset",
            "VIC-II, clock and mains – takes effect at the next power cycle",
        );
        let mut vic = cfg.machine.vic_model();
        let mut changed = false;
        for m in VicModel::ALL {
            let note = match m {
                VicModel::Mos6569 => "original C64, 50 Hz",
                VicModel::Mos8565 => "C64C – grey dots on color writes",
                VicModel::Mos6567R8 => "USA/Japan, 1.0227 MHz, 60 Hz",
                VicModel::Mos6567R56A => "early NTSC breadbin, 64 cycles per line",
                VicModel::Mos8562 => "NTSC C64C – grey dots",
                VicModel::Mos8565Early => "first C64C chips",
            };
            let text = format!("{} – {note}", m.preset_label());
            changed |= ui.radio_value(&mut vic, m, text).changed();
        }
        if running != vic {
            ui.label(RichText::new(format!("running: {}", running.preset_label())).color(MUTED));
        }
        if changed {
            cfg.machine.vic = vic.name().into();
            self.emu(Cmd::Vic(vic));
            self.actions.push(Action::Config);
        }
        ui.add_space(10.0);
        self.modem_section(ui, cfg, v);
        ui.add_space(10.0);
        self.update_section(ui);
        if cfg!(target_os = "linux") {
            ui.add_space(6.0);
            if ui
                .checkbox(&mut cfg.ui.app_menu, "Show badline in the app menu")
                .on_hover_text("~/.local/share/applications/badline.desktop + icon")
                .changed()
            {
                self.actions.push(Action::AppMenu);
            }
        }
    }

    /// Updates (#129): badline contacts GitHub only when this button is pressed.
    /// Modem (#77) with phone book (#78): terminal programs dial `ATDT host:port` or
    /// a phone book number/position; the call is a TCP (telnet) connection.
    fn modem_section(&mut self, ui: &mut egui::Ui, cfg: &mut Config, v: &View) {
        let link = v.status.modem.as_ref().map(|m| match &m.link {
            crate::modem_net::Link::Idle => format!("{} · on hook", m.iface),
            crate::modem_net::Link::Dialing(n) => format!("{} · dialing {n}", m.iface),
            crate::modem_net::Link::Connected(n) => format!(
                "{} · connected to {n} at {} baud · {} / {} bytes",
                m.iface, m.baud, m.bytes.0, m.bytes.1
            ),
        });
        heading(
            ui,
            "Modem",
            link.as_deref()
                .unwrap_or("ATDT host:port dials a telnet BBS"),
        );
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label("Interface:");
            for (name, label, tip) in [
                ("off", "Off", "no modem"),
                (
                    "userport",
                    "User port",
                    "RS-232 on the user port, 300-2400 baud (KERNAL OPEN 2,2 and most \
                     terminal programs); the rate follows the program's \"AT\"",
                ),
                (
                    "swiftlink",
                    "SwiftLink $DE00",
                    "6551 ACIA cartridge, up to 38400 baud, interrupts on NMI \
                     (CCGMS, Novaterm, Striketerm: SwiftLink at $DE00)",
                ),
                ("swiftlink-df", "$DF00", "SwiftLink at $DF00"),
            ] {
                if ui
                    .add(egui::Button::selectable(
                        cfg.modem.interface == name,
                        px(label, 14.0),
                    ))
                    .on_hover_text(tip)
                    .clicked()
                    && cfg.modem.interface != name
                {
                    cfg.modem.interface = name.into();
                    changed = true;
                }
            }
        });
        changed |= ui
            .checkbox(&mut cfg.modem.sound, "Dial and handshake sounds")
            .changed();
        let mut terminal = false;
        ui.horizontal(|ui| {
            terminal = ui
                .add(primary("Start terminal"))
                .on_hover_text(
                    "badline's own PETSCII terminal with this phone book: \
                     switches the modem to SwiftLink $DE00 and restarts the C64",
                )
                .clicked();
            ui.label(
                RichText::new("RETURN dials · F1 hangs up · T for AT commands")
                    .color(MUTED)
                    .small(),
            );
        });
        if terminal && cfg.modem.interface != "swiftlink" {
            cfg.modem.interface = "swiftlink".into();
            changed = true;
        }
        ui.label(
            RichText::new(
                "Phone book: ATDT 1 dials the first entry, or dial an entry's number. \
                 Address = host or host:port (port 23 if missing).",
            )
            .color(MUTED)
            .small(),
        );
        let mut remove = None;
        egui::Grid::new("phonebook")
            .num_columns(5)
            .spacing([8.0, 4.0])
            .show(ui, |ui| {
                for (i, e) in cfg.modem.phonebook.iter_mut().enumerate() {
                    ui.label(RichText::new(format!("{}", i + 1)).color(MUTED));
                    changed |= ui
                        .add_sized(
                            [170.0, 20.0],
                            egui::TextEdit::singleline(&mut e.name).hint_text("name"),
                        )
                        .lost_focus();
                    changed |= ui
                        .add_sized(
                            [230.0, 20.0],
                            egui::TextEdit::singleline(&mut e.host).hint_text("host:port"),
                        )
                        .lost_focus();
                    changed |= ui
                        .add_sized(
                            [80.0, 20.0],
                            egui::TextEdit::singleline(&mut e.number).hint_text("number"),
                        )
                        .lost_focus();
                    if ui.small_button("×").on_hover_text("remove").clicked() {
                        remove = Some(i);
                    }
                    ui.end_row();
                }
            });
        if let Some(i) = remove {
            cfg.modem.phonebook.remove(i);
            changed = true;
        }
        if ui.button(px("Add entry", 14.0)).clicked() {
            cfg.modem.phonebook.push(crate::modem_net::Entry {
                name: String::new(),
                host: String::new(),
                number: String::new(),
            });
        }
        if changed {
            self.emu(Cmd::Modem(
                cfg.modem.interface(),
                cfg.modem.phonebook.clone(),
                cfg.modem.sound,
            ));
            self.actions.push(Action::Config);
        }
        if terminal {
            let book = cfg.modem.phonebook.clone();
            self.guarded(
                v.status,
                &[],
                false,
                false,
                Pending::Emu(Cmd::Terminal(book)),
            );
        }
    }

    fn update_section(&mut self, ui: &mut egui::Ui) {
        heading(
            ui,
            "Updates",
            &format!(
                "badline {} · checks only when you ask",
                crate::update::CURRENT
            ),
        );
        let busy = matches!(
            self.update,
            UpdateView::Checking | UpdateView::Installing(_)
        );
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!busy, egui::Button::new(px("Check for updates", 14.0)))
                .on_hover_text("asks github.com for the newest release")
                .clicked()
            {
                self.actions.push(Action::CheckUpdate);
            }
            match &self.update {
                UpdateView::Idle => {}
                UpdateView::Checking => {
                    ui.label(RichText::new("checking…").color(MUTED));
                }
                UpdateView::Newest => {
                    ui.label(RichText::new("this is the newest version").color(MUTED));
                }
                UpdateView::Available { tag, page, can } => {
                    ui.label(RichText::new(format!("{tag} is available")).color(Color32::WHITE));
                    if can.is_ok() && ui.add(primary(&format!("Update to {tag}"))).clicked() {
                        self.actions.push(Action::InstallUpdate);
                    }
                    ui.hyperlink_to("release page", page);
                    if let Err(why) = can {
                        ui.label(
                            RichText::new(format!(
                                "not updating itself: {why} – update it the way it was \
                                 installed, or download it from the release page"
                            ))
                            .color(MUTED)
                            .small(),
                        );
                    }
                }
                UpdateView::Installing(tag) => {
                    ui.label(RichText::new(format!("downloading {tag}…")).color(MUTED));
                }
                UpdateView::Installed(tag) => {
                    ui.label(
                        RichText::new(format!("{tag} installed – used from the next start"))
                            .color(Color32::WHITE),
                    );
                    if ui.add(primary("Restart now")).clicked() {
                        self.actions.push(Action::RestartUpdated);
                    }
                }
                UpdateView::Failed(e) => {
                    ui.label(RichText::new(e).color(WARN));
                }
            }
        });
    }

    fn input_page(&mut self, ui: &mut egui::Ui, cfg: &mut Config, v: &View) {
        heading(ui, "Keyboard", "how PC keys reach the C64");
        let mut changed = false;
        for mode in KeyboardMode::ALL {
            let text = match mode {
                KeyboardMode::Symbolic => {
                    "Symbolic – types what the PC key says (any layout: DE, US, …)"
                }
                KeyboardMode::Positional => {
                    "Positional – C64 keys in the places of a US PC keyboard"
                }
                KeyboardMode::Keyrah => "Keyrah V2 – original C64 keyboard (emulator switch)",
            };
            changed |= ui
                .radio_value(&mut cfg.input.keyboard, mode, text)
                .changed();
        }
        ui.add_space(10.0);
        heading(ui, "Joysticks", "pad 1 → port 2, pad 2 → port 1");
        changed |= ui
            .checkbox(&mut cfg.input.swap_ports, "Swap ports (F9)")
            .changed();
        let numpad_text = if cfg.input.keyboard == KeyboardMode::Keyrah {
            "Numpad joystick (Keyrah: always on, its own ports)"
        } else {
            "Numpad joystick: 8/2/4/6 + diagonals, fire 5/0/right Ctrl"
        };
        changed |= ui
            .add_enabled(
                cfg.input.keyboard != KeyboardMode::Keyrah,
                egui::Checkbox::new(&mut cfg.input.numpad_joystick, numpad_text),
            )
            .changed();
        // POT devices (M6d S2): plugged in next to the joystick; a 1351 or paddles
        // follow the host mouse once a click into the picture captures it (#20).
        for port in 0..2 {
            ui.horizontal(|ui| {
                ui.label(format!("Port {} device", port + 1));
                let before = cfg.input.port_devices[port].clone();
                egui::ComboBox::from_id_salt(("potdev", port))
                    .selected_text(cfg.input.port_device(port).name())
                    .show_ui(ui, |ui| {
                        for n in badline_core::c64::input::PotDevice::NAMES {
                            ui.selectable_value(
                                &mut cfg.input.port_devices[port],
                                n.to_string(),
                                n,
                            );
                        }
                    });
                if cfg.input.port_devices[port] != before {
                    self.emu(Cmd::PortDevice(port, cfg.input.port_device(port)));
                    changed = true;
                }
            });
        }
        if (0..2).any(|p| super::mouse::drives(&cfg.input.port_device(p))) {
            ui.horizontal(|ui| {
                ui.label("Mouse speed");
                changed |= ui
                    .add(
                        egui::Slider::new(&mut cfg.input.mouse_speed, 25..=400)
                            .suffix(" %")
                            .logarithmic(true),
                    )
                    .changed();
            });
            ui.label(
                RichText::new(format!(
                    "Click into the picture to capture the mouse (1351: buttons = fire / up; \
                     paddles: x = A, y = B, buttons = fire A / B); middle click or {} \
                     releases it",
                    cfg.hotkeys
                        .chords(super::hotkeys::Hot::MouseCapture)
                        .first()
                        .map(String::as_str)
                        .unwrap_or("its hotkey")
                ))
                .small()
                .color(MUTED),
            );
        }
        ui.add_space(6.0);
        egui::Grid::new("pads").striped(true).show(ui, |ui| {
            if v.pads.is_empty() {
                ui.label(RichText::new("No gamepad connected").color(MUTED));
                ui.end_row();
            }
            for (n, name) in v.pads.iter().enumerate() {
                let port = super::pads::port_of_pad(n, cfg.input.swap_ports);
                ui.label(format!("Pad {}", n + 1));
                ui.label(name);
                ui.label(if n < 2 {
                    format!("port {}", port + 1)
                } else {
                    "unused".into()
                });
                ui.end_row();
            }
        });
        if changed {
            self.actions.push(Action::Config);
        }
    }

    fn video_page(&mut self, ui: &mut egui::Ui, cfg: &mut Config, v: &View) {
        let aspect = super::geometry::aspect(v.status.model);
        let sub = format!(
            "{} pixel aspect {aspect}, sharp scaling",
            if v.status.model.is_ntsc() {
                "NTSC"
            } else {
                "PAL"
            }
        );
        heading(ui, "Video", &sub);
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label("Picture");
            for (name, label) in [
                ("visible", "Visible 384×272"),
                ("full", "Full 504×312"),
                ("window", "Screen 320×200"),
                ("smart", "Smart"),
            ] {
                if ui
                    .add(egui::Button::selectable(cfg.video.crop == name, label))
                    .clicked()
                {
                    cfg.video.crop = name.into();
                    changed = true;
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Look");
            for (name, label, _) in super::crt::PRESETS {
                if ui
                    .add(egui::Button::selectable(cfg.video.crt == name, label))
                    .on_hover_text(match name {
                        "off" => "sharp pixels, as the VIC-II draws them",
                        "1084s" => {
                            "Commodore 1084S on S-Video: fine scanlines, slot mask, a little glow"
                        }
                        "tv" => "CRT television on composite: softer, colour fringes, curved",
                        "pvm" => "studio monitor: very sharp, strong scanlines, aperture grille",
                        _ => "light scanlines, no mask – for small displays",
                    })
                    .clicked()
                {
                    cfg.video.crt = name.into();
                    changed = true;
                }
            }
            ui.label(RichText::new("Alt+C").color(MUTED).small());
        });
        changed |= ui
            .checkbox(
                &mut cfg.video.anti_stutter,
                "Anti-Micro-Stuttering (blend 50 Hz frames to the display rate)",
            )
            .changed();
        ui.label(
            egui::RichText::new(
                "Smart: the screen plus whatever the program draws into the border, \
                 adjusted smoothly",
            )
            .small()
            .weak(),
        );
        changed |= ui
            .checkbox(&mut cfg.video.integer_scale, "Integer scaling")
            .changed();
        changed |= ui
            .checkbox(&mut cfg.video.force_43, "Stretch to 4:3")
            .changed();
        changed |= ui
            .checkbox(&mut cfg.video.status_line, "Status line")
            .changed();
        changed |= ui
            .checkbox(
                &mut cfg.video.osd,
                "On-screen display (messages, warp and pause in the picture)",
            )
            .changed();
        changed |= ui
            .checkbox(
                &mut cfg.video.telemetry,
                "Display telemetry (Alt+T): strategy, rates, jitter, speed, audio",
            )
            .changed();
        if ui
            .add(egui::Button::selectable(v.fullscreen, "Fullscreen (F11)"))
            .clicked()
        {
            self.actions.push(Action::Fullscreen);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .button("Display setup…")
                .on_hover_text(
                    "Test picture, compare the display strategies, tune the latency (Alt+D)",
                )
                .clicked()
            {
                self.actions.push(Action::DisplaySetup);
            }
            ui.label(RichText::new(format!("now: {}", v.sync)).color(MUTED));
        });
        changed |= ui
            .checkbox(
                &mut cfg.display.setup_prompt,
                "Suggest the display setup when the picture is not smooth",
            )
            .changed();
        ui.add_space(8.0);
        changed |= ui
            .checkbox(
                &mut cfg.display.auto_mode,
                "Switch the display mode automatically (also in a window)",
            )
            .on_hover_text(
                "While badline's window is on a display, that display runs the mode that \
                 shows every C64 frame evenly (50 Hz, 100 Hz …) – also a rate the display \
                 does not list when it declares a matching range (confirmed once with any \
                 key). Back to the old mode on another display, minimised, paused or quit.",
            )
            .changed();
        if ui
            .checkbox(
                &mut cfg.display.bfi,
                "Black frame insertion (Alt+B) – sharper motion, darker, flickers",
            )
            .on_hover_text(
                "Needs a fixed 100 Hz+ display locked to the C64 (100, 150, 200 Hz …). \
                 Not for people sensitive to flicker.",
            )
            .changed()
        {
            self.actions.push(Action::Bfi);
        }
        if cfg.display.bfi {
            ui.label(
                RichText::new("Warning: flickers at 50 Hz – stop if it strains your eyes")
                    .color(Color32::from_rgb(0xE0, 0xB0, 0x40)),
            );
            ui.horizontal(|ui| {
                ui.label("Brightness compensation");
                changed |= ui
                    .add(
                        egui::Slider::new(&mut cfg.display.bfi_compensation, 0.0..=2.0)
                            .custom_formatter(|v, _| format!("{:.0} %", v * 100.0)),
                    )
                    .on_hover_text(
                        "100 % gives back what the black refreshes take. Slow (VA) panels \
                         lose more – up to 200 % helps there; bright colours then clip.",
                    )
                    .changed();
            });
            changed |= ui
                .checkbox(
                    &mut cfg.display.rolling_scan,
                    "Rolling scan from 200 Hz (CRT-like beam, experimental)",
                )
                .changed();
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .button("Screenshot")
                .on_hover_text("Ctrl+F11 · PNG of the picture area chosen above")
                .clicked()
            {
                self.actions.push(Action::Screenshot);
            }
            if ui
                .button("Rip assets")
                .on_hover_text(
                    "Alt+R · watch the program for 10 s and save its character sets, \
                     bitmaps, sprites and music (PSID) into a rip-… folder there",
                )
                .clicked()
            {
                self.actions.push(Action::Rip);
            }
            ui.label("to");
            let dir = self
                .shot_dir
                .get_or_insert_with(|| cfg.video.screenshot_dir().display().to_string());
            let r = ui.add(egui::TextEdit::singleline(dir).desired_width(320.0));
            if r.lost_focus() {
                let d = dir.trim();
                let new = if d.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(d))
                };
                if new != cfg.video.screenshot_dir {
                    cfg.video.screenshot_dir = new;
                    changed = true;
                }
                // Empty = default folder: show it again.
                self.shot_dir = None;
            }
        });
        if changed {
            self.actions.push(Action::Config);
        }
    }

    fn audio_page(&mut self, ui: &mut egui::Ui, cfg: &mut Config, v: &View) {
        heading(ui, "Audio", "48 kHz · 20 ms target latency");
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label("Volume");
            changed |= ui
                .add(egui::Slider::new(&mut cfg.audio.volume, 0..=100).suffix(" %"))
                .changed();
            changed |= ui.checkbox(&mut cfg.audio.mute, "Mute").changed();
        });
        if !v.status.has_audio {
            ui.label(RichText::new("No audio device – running silent").color(WARN));
        }
        if changed {
            self.emu(Cmd::Volume(volume(cfg)));
            self.actions.push(Action::Config);
        }
        ui.add_space(10.0);
        heading(ui, "Output stage", "C64 board between SID and A/V jack");
        let mut board = cfg.audio.board();
        let mut changed = false;
        for (b, text) in [
            (Board::Auto, "Auto – board that matches the SID chip"),
            (Board::B250407, "250407 – breadbin"),
            (Board::B250469, "250469 – C64C"),
            (Board::Off, "Off – raw chip output"),
        ] {
            changed |= ui.radio_value(&mut board, b, text).changed();
        }
        if changed {
            cfg.audio.board = board.name().into();
            self.emu(Cmd::Board(board));
            self.actions.push(Action::Config);
        }
        ui.add_space(6.0);
        if ui
            .checkbox(
                &mut cfg.audio.digiboost,
                "Digi boost – 8580 mod that makes volume-register samples audible",
            )
            .changed()
        {
            self.emu(Cmd::Digiboost(cfg.audio.digiboost));
            self.actions.push(Action::Config);
        }
        if ui
            .checkbox(
                &mut cfg.audio.keep_pitch,
                "Keep the pitch when the speed follows the display (time stretch)",
            )
            .on_hover_text(
                "A display lock can run the C64 up to 1 % slow or fast (99.98 Hz: −0.27 %). \
                 Off: the music plays that much lower/higher. On: WSOLA keeps the pitch \
                 (adds ~20 ms latency).",
            )
            .changed()
        {
            self.emu(Cmd::KeepPitch(cfg.audio.keep_pitch));
            self.actions.push(Action::Config);
        }
    }

    fn side(&mut self, ui: &mut egui::Ui, cfg: &Config, v: &View) {
        Frame::new()
            .fill(Color32::from_black_alpha(30))
            .corner_radius(CornerRadius {
                nw: 0,
                sw: 0,
                ne: 14,
                se: 14,
            })
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(222.0);
                ui.set_min_height(ui.available_height());
                let st = v.status;
                ui.label(px("Performance", 14.0).color(Color32::WHITE));
                egui::Grid::new("perf").num_columns(2).show(ui, |ui| {
                    kv(ui, "Speed", &format!("{:.0} %", v.speed));
                    ui.end_row();
                    kv(ui, "Display", &format!("{:.0} fps", v.fps));
                    ui.end_row();
                    kv(ui, "Sync", v.sync);
                    ui.end_row();
                    kv(
                        ui,
                        "Anti-Micro-Stuttering",
                        if v.warp {
                            "warp"
                        } else if cfg.video.anti_stutter {
                            "on"
                        } else {
                            "off"
                        },
                    );
                    ui.end_row();
                });
                ui.add_space(8.0);
                ui.label(px("Audio", 14.0).color(Color32::WHITE));
                egui::Grid::new("audio").num_columns(2).show(ui, |ui| {
                    let ms = st.fill as f32 * 1000.0 / st.audio_rate.max(1) as f32;
                    let dev = (st.rate as f64 / st.audio_rate.max(1) as f64 - 1.0) * 100.0;
                    kv(ui, "Rate", &format!("{} Hz {dev:+.2} %", st.audio_rate));
                    ui.end_row();
                    kv(ui, "Buffer", &format!("{ms:.1} ms"));
                    ui.end_row();
                    kv(ui, "Underruns", &st.underruns.to_string());
                    ui.end_row();
                });
                let frac = st.fill as f32 / (2 * st.target.max(1)) as f32;
                ui.add(
                    egui::ProgressBar::new(frac.min(1.0))
                        .desired_width(222.0)
                        .desired_height(6.0),
                );
                ui.add_space(8.0);
                ui.label(px("Input", 14.0).color(Color32::WHITE));
                egui::Grid::new("input").num_columns(2).show(ui, |ui| {
                    for port in 0..2 {
                        let pad = (0..v.pads.len().min(2))
                            .find(|&n| super::pads::port_of_pad(n, cfg.input.swap_ports) == port);
                        let mut s = pad.map(|n| format!("Pad {}", n + 1)).unwrap_or("—".into());
                        if cfg.input.numpad_joystick
                            && cfg.input.keyboard != KeyboardMode::Keyrah
                            && super::pads::port_of_pad(0, cfg.input.swap_ports) == port
                        {
                            s.push_str(" + numpad");
                        }
                        kv(ui, &format!("Port {}", port + 1), &s);
                        ui.end_row();
                    }
                    kv(ui, "Keyboard", cfg.input.keyboard.label());
                    ui.end_row();
                });
                if ui.button(px("Swap ports  F9", 14.0)).clicked() {
                    self.actions.push(Action::SwapPorts);
                }
                ui.add_space(8.0);
                ui.label(px("Machine", 14.0).color(Color32::WHITE));
                ui.horizontal_wrapped(|ui| {
                    if ui.button(px("Reset", 14.0)).clicked() {
                        self.emu(Cmd::Reset);
                    }
                    if ui.button(px("Power", 14.0)).clicked() {
                        self.emu(Cmd::HardReset);
                    }
                    if ui
                        .add(egui::Button::selectable(v.warp, px("Warp F10", 14.0)))
                        .clicked()
                    {
                        self.emu(Cmd::Warp(!v.warp));
                    }
                });
                if let Some(m) = v.message {
                    ui.add_space(8.0);
                    ui.label(RichText::new(m).color(WARN).small());
                }
            });
    }
}

/// Output volume factor from the config.
pub fn volume(cfg: &Config) -> f32 {
    if cfg.audio.mute {
        0.0
    } else {
        cfg.audio.volume.min(100) as f32 / 100.0
    }
}

fn keys_page_rest(ui: &mut egui::Ui, cfg: &mut Config) {
    ui.add_space(10.0);
    heading(
        ui,
        "C64 keys",
        &format!("{} keyboard", cfg.input.keyboard.label()),
    );
    let rows: &[(&str, &str)] = match cfg.input.keyboard {
        KeyboardMode::Symbolic => &[
            ("Esc", "RUN/STOP"),
            ("Page Up", "RESTORE"),
            ("Tab", "CTRL"),
            ("left Ctrl", "C="),
            ("Home", "CLR/HOME"),
            ("Backspace / Del", "INST/DEL"),
            ("Insert", "INST (Shift+DEL)"),
            ("\\  ^  _", "£  ↑  ←"),
            ("F2 F4 F6 F8", "Shift+F1/F3/F5/F7"),
        ],
        KeyboardMode::Positional => &[
            ("Esc", "RUN/STOP"),
            ("Page Up", "RESTORE"),
            ("Tab", "CTRL"),
            ("left Ctrl", "C="),
            ("Home", "CLR/HOME"),
            ("Backspace / Del", "INST/DEL"),
            ("Insert", "£"),
            ("End", "↑"),
            ("` (left of 1)", "←"),
            ("- = [ ] ; ' \\", "+ − @ * : ; ="),
        ],
        KeyboardMode::Keyrah => &[
            ("RUN/STOP", "Esc"),
            ("RESTORE", "Page Up"),
            ("C=", "Ctrl"),
            ("CTRL", "Tab"),
            ("£ / ↑", "Insert / Delete"),
            ("joystick port 1", "numpad 9/3/7/1, fire 0"),
            ("joystick port 2", "numpad 8/2/4/6, fire 5"),
        ],
    };
    table(ui, "c64keys", rows);
}

fn table(ui: &mut egui::Ui, id: &str, rows: &[(&str, &str)]) {
    egui::Grid::new(id).striped(true).show(ui, |ui| {
        for (k, v) in rows {
            ui.label(RichText::new(*k).monospace());
            ui.label(*v);
            ui.end_row();
        }
    });
}

pub(super) fn heading(ui: &mut egui::Ui, title: &str, sub: &str) {
    ui.horizontal(|ui| {
        ui.label(px(title, 16.0).color(Color32::WHITE));
        ui.label(RichText::new(sub).color(MUTED).small());
    });
    ui.add_space(2.0);
}

fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(px(text.to_string(), 14.0).color(Color32::WHITE))
        .fill(LBLUE)
        .stroke(Stroke::new(1.0, ACCENT))
}

fn kv(ui: &mut egui::Ui, k: &str, v: &str) {
    ui.label(RichText::new(k).color(MUTED));
    ui.label(RichText::new(v).monospace());
}

fn pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(color.gamma_multiply(0.2))
        .corner_radius(8)
        .inner_margin(Margin::symmetric(6, 0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).color(color));
        });
}

/// Drive LED with brightness 0..=1.
fn led_color(ui: &mut egui::Ui, color: Color32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), size * 0.8, color.gamma_multiply(0.25));
    ui.painter().circle_filled(rect.center(), size / 2.0, color);
}

fn led(ui: &mut egui::Ui, level: f32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let off = Color32::from_rgb(0x4A, 0x20, 0x20);
    let c = lerp(off, LED_RED, level.clamp(0.0, 1.0));
    if level > 0.05 {
        ui.painter().circle_filled(
            rect.center(),
            size * 0.8,
            LED_RED.gamma_multiply(0.25 * level),
        );
    }
    ui.painter().circle_filled(rect.center(), size / 2.0, c);
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Slim translucent line at the bottom: drive LEDs + tracks, ports, keyboard mode,
/// speed, FPS, last message.
/// On-screen display at the top left of the picture: warp/pause badges and the
/// current message (fades out). Not interactable, also in fullscreen.
fn osd(ctx: &egui::Context, v: &View) {
    let msg = v.message;
    if !v.warp && !v.paused && msg.is_none() {
        return;
    }
    let alpha = v.message_left.clamp(0.0, 1.0);
    egui::Area::new(egui::Id::unique("osd"))
        .anchor(Align2::LEFT_TOP, [12.0, 12.0])
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                let badge = |ui: &mut egui::Ui, text: &str, fill: Color32| {
                    Frame::new()
                        .fill(fill)
                        .corner_radius(6.0)
                        .inner_margin(Margin::symmetric(8, 3))
                        .show(ui, |ui| ui.label(px(text, 14.0).color(Color32::WHITE)));
                };
                if v.paused {
                    badge(
                        ui,
                        "PAUSED",
                        Color32::from_rgba_unmultiplied(160, 60, 60, 220),
                    );
                } else if v.warp {
                    badge(
                        ui,
                        "WARP",
                        Color32::from_rgba_unmultiplied(80, 70, 170, 220),
                    );
                }
                if let Some(m) = msg {
                    let a = |c: u8| (c as f32 * alpha) as u8;
                    Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(10, 10, 18, a(200)))
                        .corner_radius(6.0)
                        .inner_margin(Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.set_max_width(ctx.content_rect().width() * 0.7);
                            ui.label(
                                RichText::new(m)
                                    .size(13.0)
                                    .color(Color32::from_rgba_unmultiplied(255, 255, 255, a(255))),
                            );
                        });
                }
            });
        });
}

/// Display telemetry (Alt+T): top right, monospace.
fn telemetry_box(ctx: &egui::Context, lines: &[String]) {
    egui::Area::new(egui::Id::unique("telemetry"))
        .anchor(Align2::RIGHT_TOP, [-12.0, 12.0])
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            Frame::new()
                .fill(Color32::from_rgba_unmultiplied(10, 10, 18, 200))
                .corner_radius(6.0)
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    for l in lines {
                        ui.label(
                            RichText::new(l)
                                .monospace()
                                .size(12.0)
                                .color(Color32::from_gray(225)),
                        );
                    }
                });
        });
}

/// A label in a slot as wide as `widest` would be, right-aligned: changing digits
/// (99 → 100 fps) don't move the labels next to it.
fn fixed_label(ui: &mut egui::Ui, text: RichText, widest: &str) {
    let font = egui::FontId::new(14.0, pixel());
    let w = ui.fonts_mut(|f| {
        f.layout_no_wrap(widest.to_string(), font, Color32::WHITE)
            .size()
            .x
    });
    ui.allocate_ui_with_layout(
        Vec2::new(w, ui.available_height()),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.set_min_width(w);
            ui.label(text);
        },
    );
}

fn status_line(ctx: &egui::Context, cfg: &Config, v: &View) {
    // Inside the C64 picture, whatever the window's shape (KC 2026-12-05); a
    // window narrower than the bar's contents still gets the whole width.
    let screen = ctx.content_rect();
    let pic = v.picture.intersect(screen);
    let (left, width) = if pic.width() >= 360.0 {
        (pic.min.x, pic.width())
    } else {
        (screen.min.x, screen.width())
    };
    let bottom = pic.max.y.min(screen.max.y);
    egui::Area::new(egui::Id::unique("status"))
        .fixed_pos(egui::pos2(left, bottom - STATUS_H))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            Frame::new()
                .fill(Color32::from_rgba_unmultiplied(10, 10, 18, 170))
                .inner_margin(Margin::symmetric(12, 3))
                .show(ui, |ui| {
                    ui.set_width(width - 24.0);
                    ui.set_height(STATUS_H - 6.0);
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let f = |t: String| px(t, 14.0).color(Color32::from_rgb(200, 200, 216));
                        for (i, d) in v.status.drives.iter().enumerate() {
                            if d.mode == DriveMode::Off {
                                continue;
                            }
                            led(ui, d.led, 8.0);
                            ui.label(f(drive_text(8 + i, d)));
                            ui.add_space(10.0);
                        }
                        if let Some(t) = &v.status.tape {
                            led(ui, t.motor as u8 as f32, 8.0);
                            ui.label(f(tape_text(t)));
                            ui.add_space(10.0);
                        }
                        if let Some(m) = &v.status.modem {
                            let (on, text) = match &m.link {
                                crate::modem_net::Link::Idle => (None, String::new()),
                                crate::modem_net::Link::Dialing(n) => {
                                    (Some(0.5), format!("dialing {n}"))
                                }
                                crate::modem_net::Link::Connected(n) => (Some(1.0), n.clone()),
                            };
                            if let Some(level) = on {
                                led(ui, level, 8.0);
                                let short: String = text.chars().take(32).collect();
                                ui.label(f(format!("modem {short}")));
                                ui.add_space(10.0);
                            }
                        }
                        if let Some(m) = v.message.filter(|_| !cfg.video.osd) {
                            ui.add(
                                egui::Label::new(RichText::new(m).color(WARN).size(12.0))
                                    .truncate(),
                            );
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 16.0;
                            fixed_label(ui, f(format!("{:.0} fps", v.fps)), "000 fps");
                            if !v.sync.is_empty() {
                                ui.label(f(v.sync.to_string()));
                            }
                            let speed = if v.paused {
                                "paused".to_string()
                            } else if v.warp {
                                format!("{:.0} % warp", v.speed)
                            } else {
                                format!("{:.0} %", v.speed)
                            };
                            let widest = if v.warp { "0000 % warp" } else { "000 %" };
                            fixed_label(ui, f(speed), widest);
                            ui.label(f(cfg.input.keyboard.label().to_string()));
                            // Right to left: port 2 first.
                            for port in [1, 0] {
                                ui.label(f(port_text(cfg, v, port)));
                            }
                        });
                    });
                });
        });
}

/// What is plugged into control port `port` (0/1): pads, the numpad joystick and
/// the POT device, e.g. "P2: pad 1+numpad", "P1: paddles", "P1: –".
fn port_text(cfg: &Config, v: &View, port: usize) -> String {
    let mut parts: Vec<String> = Vec::new();
    for n in 0..v.pads.len().min(2) {
        if super::pads::port_of_pad(n, cfg.input.swap_ports) == port {
            parts.push(format!("pad {}", n + 1));
        }
    }
    if cfg.input.numpad_joystick && super::pads::port_of_pad(0, cfg.input.swap_ports) == port {
        parts.push("numpad".into());
    }
    let dev = cfg.input.port_devices[port].as_str();
    if !dev.is_empty() && dev != "none" {
        parts.push(dev.to_string());
    }
    if parts.is_empty() {
        parts.push("–".into());
    }
    format!("P{}: {}", port + 1, parts.join("+"))
}

fn tape_text(t: &TapeStatus) -> String {
    let key = match t.button {
        TapeKey::Stop => "■",
        TapeKey::Play => "▶",
        TapeKey::Record => "●",
        TapeKey::FastForward => "»",
        TapeKey::Rewind => "«",
    };
    format!("tape {key} {:03}", t.counter)
}

/// m:ss
fn mmss(secs: f64) -> String {
    let s = secs as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// A free `new-tape[-N].tap` in the last directory (or the home directory).
fn blank_tape_path(cfg: &Config) -> PathBuf {
    let dir = cfg
        .last_dir
        .clone()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    (0..)
        .map(|i| {
            dir.join(if i == 0 {
                "new-tape.tap".to_string()
            } else {
                format!("new-tape-{i}.tap")
            })
        })
        .find(|p| !p.exists())
        .unwrap()
}

fn drive_text(dev: usize, d: &DriveStatus) -> String {
    match d.mode {
        DriveMode::Off => String::new(),
        DriveMode::Virtual => format!("{dev}: vdrive"),
        DriveMode::True1541 if !d.has_disk => format!("{dev}: empty"),
        DriveMode::True1541 => format!("{dev}: T{:.1}", d.track()),
    }
}

pub fn has_ext(p: &Path, exts: &[&str]) -> bool {
    p.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|e| exts.contains(&e.as_str()))
}

/// In-overlay file browser (no native dialogs: no GTK/portal dependency, same look
/// everywhere, works on the Pi).
pub struct FileBrowser {
    /// Folder shown, or a zip/7z archive whose members are shown.
    pub dir: PathBuf,
    exts: Vec<String>,
    entries: Vec<(String, Entry)>,
    selected: Option<usize>,
    /// The selected archive member, extracted (see [`crate::archive::extract`]).
    extracted: Option<PathBuf>,
    filter: String,
    error: Option<String>,
    /// Folders can be picked (virtual drive host folders, ROM folder).
    pub dirs_pickable: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Entry {
    Dir,
    /// zip/7z: opens like a folder.
    Archive,
    File,
}

/// Where archive members are extracted to before they are opened.
pub fn archive_cache() -> PathBuf {
    crate::archive::cache_dir()
}

impl FileBrowser {
    pub fn new(dir: PathBuf, exts: &[&str]) -> FileBrowser {
        let mut b = FileBrowser {
            dir,
            exts: exts.iter().map(|e| e.to_string()).collect(),
            entries: Vec::new(),
            selected: None,
            extracted: None,
            filter: String::new(),
            error: None,
            dirs_pickable: false,
        };
        b.refresh();
        b
    }

    fn in_archive(&self) -> bool {
        self.dir.is_file() && crate::archive::is_archive(&self.dir)
    }

    pub fn refresh(&mut self) {
        self.entries.clear();
        self.selected = None;
        self.extracted = None;
        self.error = None;
        if self.in_archive() {
            let exts: Vec<&str> = self.exts.iter().map(String::as_str).collect();
            match crate::archive::media(&self.dir, &exts) {
                Ok(m) => self.entries = m.into_iter().map(|n| (n, Entry::File)).collect(),
                Err(e) => self.error = Some(e),
            }
            return;
        }
        match std::fs::read_dir(&self.dir) {
            Ok(rd) => {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') {
                        continue;
                    }
                    let path = e.path();
                    let ext = Path::new(&name)
                        .extension()
                        .map(|x| x.to_string_lossy().to_ascii_lowercase());
                    let kind = if path.is_dir() {
                        Entry::Dir
                    } else if !self.exts.is_empty() && crate::archive::is_archive(&path) {
                        Entry::Archive
                    } else if ext.is_some_and(|x| self.exts.contains(&x)) {
                        Entry::File
                    } else {
                        continue;
                    };
                    self.entries.push((name, kind));
                }
                self.entries.sort_by(|a, b| {
                    (b.1 == Entry::Dir)
                        .cmp(&(a.1 == Entry::Dir))
                        .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
                });
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    /// Show `dir` (a folder or an archive).
    pub fn cd(&mut self, dir: PathBuf) {
        self.dir = dir;
        self.filter.clear();
        self.refresh();
    }

    pub fn selected_path(&self) -> Option<PathBuf> {
        if self.in_archive() {
            return self.extracted.clone();
        }
        match self.selected {
            Some(i) => self
                .entries
                .get(i)
                .filter(|(_, k)| *k != Entry::Archive)
                .map(|(n, _)| self.dir.join(n)),
            None if self.dirs_pickable => Some(self.dir.clone()),
            None => None,
        }
    }

    /// Extract the archive member `name`; errors go to the error line.
    fn extract(&mut self, name: &str) -> Option<PathBuf> {
        match crate::archive::extract(&self.dir, name, &archive_cache()) {
            Ok(p) => {
                self.error = None;
                Some(p)
            }
            Err(e) => {
                self.error = Some(e);
                None
            }
        }
    }

    /// Draw; returns a path picked by double-click (files; folders only when
    /// `dirs_pickable` – a double-click on a folder otherwise opens it). Archives
    /// open like folders; a picked member is extracted first.
    pub fn show(&mut self, ui: &mut egui::Ui, height: f32) -> Option<PathBuf> {
        let mut picked = None;
        let mut go = None;
        let mut clicked = None;
        let mut member = None;
        ui.horizontal(|ui| {
            if ui
                .small_button(px("Up", 13.0))
                .on_hover_text("parent folder")
                .clicked()
                && let Some(p) = self.dir.parent()
            {
                go = Some(p.to_path_buf());
            }
            if ui
                .small_button(px("Home", 13.0))
                .on_hover_text("home folder")
                .clicked()
                && let Some(h) =
                    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
            {
                go = Some(PathBuf::from(h));
            }
            ui.add(
                egui::Label::new(RichText::new(self.dir.display().to_string()).monospace())
                    .truncate(),
            );
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Filter").color(MUTED));
            ui.add(egui::TextEdit::singleline(&mut self.filter).desired_width(180.0));
            if self.dirs_pickable {
                ui.label(
                    RichText::new("no selection = this folder")
                        .color(MUTED)
                        .small(),
                );
            }
        });
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(WARN));
        }
        let filter = self.filter.to_lowercase();
        let inside = self.in_archive();
        Frame::new()
            .fill(Color32::from_black_alpha(50))
            .corner_radius(6)
            .inner_margin(Margin::same(4))
            .show(ui, |ui| {
                // Fixed height: dialogs around the list must not jump while filtering.
                egui::ScrollArea::vertical()
                    .max_height(height)
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for (i, (name, kind)) in self.entries.iter().enumerate() {
                            if !filter.is_empty() && !name.to_lowercase().contains(&filter) {
                                continue;
                            }
                            let text = match kind {
                                Entry::Dir => RichText::new(format!("{name}/")).color(ACCENT),
                                Entry::Archive => RichText::new(format!("{name} ▸")).color(ACCENT),
                                Entry::File => RichText::new(name.as_str()),
                            };
                            let r = ui.add(
                                egui::Button::selectable(self.selected == Some(i), text)
                                    .min_size(Vec2::new(ui.available_width(), 0.0)),
                            );
                            if r.clicked() {
                                clicked = Some(i);
                            }
                            if r.double_clicked() {
                                let p = self.dir.join(name);
                                match kind {
                                    // Folders open on double-click; picking one is
                                    // the Insert button with it selected.
                                    Entry::Dir | Entry::Archive => go = Some(p),
                                    Entry::File if inside => member = Some(name.clone()),
                                    Entry::File => picked = Some(p),
                                }
                            }
                        }
                    });
            });
        if let Some(i) = clicked {
            self.selected = Some(i);
            if inside {
                let name = self.entries[i].0.clone();
                self.extracted = self.extract(&name);
            }
        }
        if let Some(name) = member {
            picked = self.extract(&name);
        }
        if let Some(d) = go {
            self.cd(d);
        }
        picked
    }
}

/// ROM dialog state (shown instead of the emulator until ROMs are there).
pub struct RomDialog {
    pub dir: PathBuf,
    pub error: String,
    pub busy: bool,
    browser: Option<FileBrowser>,
}

pub enum RomAction {
    Download,
    UseDir(PathBuf),
    Quit,
}

impl RomDialog {
    pub fn new(dir: PathBuf, error: String) -> RomDialog {
        RomDialog {
            dir,
            error,
            busy: false,
            browser: None,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<RomAction> {
        let mut act = None;
        ctx.layer_painter(egui::LayerId::background()).rect_filled(
            ctx.content_rect(),
            0.0,
            Color32::from_rgb(0x35, 0x28, 0x79),
        );
        egui::Modal::new(egui::Id::unique("roms")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(px("C64 ROMs needed", 20.0).color(Color32::WHITE));
            ui.label(format!("No usable ROM set in {}.", self.dir.display()));
            ui.label(RichText::new(&self.error).color(MUTED).small());
            ui.add_space(4.0);
            ui.label(
                "Download fetches the stock KERNAL, BASIC, character and 1541 DOS ROMs \
                 (checksum-verified) into that folder. Or choose a folder that has them.",
            );
            ui.add_space(6.0);
            if self.busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Downloading…");
                });
                return;
            }
            let mut back = false;
            if let Some(b) = &mut self.browser {
                b.dirs_pickable = true;
                b.show(ui, 220.0);
                ui.horizontal(|ui| {
                    if ui.add(primary("Use this folder")).clicked() {
                        let dir = b
                            .selected_path()
                            .filter(|p| p.is_dir())
                            .unwrap_or_else(|| b.dir.clone());
                        act = Some(RomAction::UseDir(dir));
                    }
                    if ui.button(px("Back", 14.0)).clicked() {
                        back = true;
                    }
                });
            }
            if back {
                self.browser = None;
            }
            if self.browser.is_some() {
                return;
            }
            ui.horizontal(|ui| {
                if ui.add(primary("Download")).clicked() {
                    act = Some(RomAction::Download);
                }
                if ui.button(px("Choose folder…", 14.0)).clicked() {
                    let start = std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .unwrap_or_default();
                    self.browser = Some(FileBrowser::new(start, &[]));
                }
                if ui.button(px("Quit", 14.0)).clicked() {
                    act = Some(RomAction::Quit);
                }
            });
        });
        act
    }
}
