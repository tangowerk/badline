//! egui overlay (M24, C64 look): the tabbed menu (`ui/menu.rs` framework,
//! `ui/settings.rs`, `ui/media.rs`), start card, OSD, status line, ROM dialog.
//! Fonts (OFL, `assets/fonts`): Press Start 2P for titles, Departure Mono for text.

use crate::gui::theme as th;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{
    Align, Align2, Color32, CornerRadius, FontFamily, Frame, Layout, Margin, RichText, Stroke, Vec2,
};

mod media;
pub mod menu;
mod music;
mod settings;

use super::config::{Config, DriveMode};
use super::emu::{Cmd, DriveStatus, Status, TapeStatus};
use badline_core::c64::datasette::Button as TapeKey;

/// C64 light blue ($6C5EB5) and the lighter accent of the mockup.
pub(super) const ACCENT: Color32 = Color32::from_rgb(0x8F, 0x84, 0xE8);
pub(super) const PANEL: Color32 = Color32::from_rgba_premultiplied(13, 13, 21, 236);
pub(super) const MUTED: Color32 = Color32::from_rgb(0x88, 0x88, 0x99);
const LED_RED: Color32 = Color32::from_rgb(0xFF, 0x3B, 0x30);
/// Traffic lights in the C64 look: yellow (palette 7) and light red (10).
/// Status line height (points).
pub const STATUS_H: f32 = 24.0;

/// File types the browser offers.
/// Media the browser lists: archive media plus pictures (PNG → Koala, #6) – those
/// stay out of `archive::MEDIA_EXT` so screenshots in a game zip don't count.
pub const MEDIA_EXT: [&str; 15] = {
    let a = crate::archive::MEDIA_EXT;
    [
        a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9], a[10], "png", "koa", "kla",
        "m3u",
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

/// Install the fonts (Departure Mono, Press Start 2P) and the C64 visuals.
pub fn setup(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    // Departure Mono everywhere (M24: one C64 look); arrows (→ ↑ ←) missing
    // there come from Hack.
    let prop = fonts.families.entry(FontFamily::Proportional).or_default();
    prop.insert(0, "departure".into());
    prop.insert(1, "petscii".into());
    prop.push("Hack".into());
    let fam = prop.clone();
    fonts.families.insert(pixel(), fam);
    // Menu fonts (M24, OFL): Press Start 2P (titles, tabs), Departure Mono (rows).
    fonts.font_data.insert(
        "pressstart".into(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../../assets/fonts/PressStart2P.ttf"
        ))),
    );
    fonts.font_data.insert(
        "departure".into(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../../assets/fonts/DepartureMono-Regular.otf"
        ))),
    );
    // PETSCII graphics Departure Mono lacks (own font on its pixel grid, built by
    // `assets/fonts/petscii-supplement.py`) – directory art.
    fonts.font_data.insert(
        "petscii".into(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../../assets/fonts/BadlinePetscii.ttf"
        ))),
    );
    fonts.families.insert(
        menu::title_family(),
        vec![
            "pressstart".into(),
            "departure".into(),
            "petscii".into(),
            "Hack".into(),
        ],
    );
    fonts.families.insert(
        menu::body_family(),
        vec!["departure".into(), "petscii".into(), "Hack".into()],
    );
    ctx.set_fonts(fonts);
    apply_visuals(ctx);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 5.0);
        s.spacing.button_padding = Vec2::new(9.0, 3.0);
    });
}

/// The current theme's colours (#144) as egui visuals, square corners (M24) – the
/// same look as the menu. Call again after [`th::set`] changed the theme.
pub fn apply_visuals(ctx: &egui::Context) {
    let mut v = if th::t().light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.panel_fill = th::screen();
    v.window_fill = th::screen();
    v.window_stroke = Stroke::new(2.0, th::label());
    v.window_corner_radius = CornerRadius::ZERO;
    v.window_shadow = egui::Shadow::NONE;
    v.popup_shadow = egui::Shadow::NONE;
    v.menu_corner_radius = CornerRadius::ZERO;
    v.extreme_bg_color = th::deep();
    v.faint_bg_color = th::faint();
    v.selection.bg_fill = th::label();
    v.selection.stroke = Stroke::new(1.0, th::text());
    v.hyperlink_color = th::warn();
    v.override_text_color = None;
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, th::label());
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, th::line());
    v.widgets.inactive.weak_bg_fill = th::line();
    v.widgets.inactive.bg_fill = th::line();
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, th::text());
    v.widgets.hovered.weak_bg_fill = th::label();
    v.widgets.hovered.bg_fill = th::label();
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, th::screen());
    v.widgets.active.weak_bg_fill = th::text();
    v.widgets.active.bg_fill = th::text();
    v.widgets.active.fg_stroke = Stroke::new(1.0, th::screen());
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CornerRadius::ZERO;
        w.expansion = 0.0;
    }
    // Whatever the system's dark/light preference: the theme decides.
    ctx.set_visuals_of(egui::Theme::Dark, v.clone());
    ctx.set_visuals_of(egui::Theme::Light, v);
}

/// What the UI asks the app to do.
#[derive(Debug)]
pub enum Action {
    Emu(Cmd),
    Screenshot,
    /// Rip graphics and music into the screenshot folder (#92).
    Rip,
    /// Video recording start / stop (#57).
    Record,
    /// Download the stock ROMs while running (system check).
    FetchRoms,
    /// Download an optional ROM set (DolphinDOS, SpeedDOS) into the ROM folder.
    FetchRomSet(crate::roms::RomSet),
    /// The parallel-cable speeder setting changed (config already updated).
    Speeder,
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
    /// Save the C64 picture as a feedback topic's picture.
    FeedbackPicture(PathBuf),
    /// Write the tester feedback ZIP (the system check lines as shown).
    FeedbackPackage(Vec<String>),
    /// Show a file (selected) or folder in the file manager.
    ShowFile(PathBuf),
    /// Save the instant replay (#56) as MP4 or GIF (true).
    SaveReplay(bool),
    /// Degauss the CRT look (#29).
    Degauss,
    /// Write the third-party license texts to the data folder and open them.
    OpenLicenses,
    /// Show a short notice in the picture (OSD).
    Notice(String),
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
    /// Held buttons (`padmap::BUTTONS` names) and left stick per connected pad.
    pub pad_live: &'a [(Vec<&'static str>, (f32, f32))],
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
    /// Sprite hitboxes (#94) in points: sprite number and rectangle.
    pub hitboxes: &'a [(u8, egui::Rect)],
    /// Optional ROM sets and whether they are in the ROM folder.
    pub rom_sets: &'a [(crate::roms::RomSet, bool)],
    /// SID oscilloscope traces (#39): voices 1-3 and the mix, when shown.
    pub scope: Option<std::sync::Arc<[Vec<i16>; 4]>>,
    /// Spectrum bands (#40), when shown.
    pub spectrum: Option<std::sync::Arc<[f32; super::spectrum::BANDS]>>,
}

pub struct Ui {
    pub open: bool,
    /// Updater state (set by the app).
    pub update: UpdateView,
    /// Tester feedback topics (loaded on first use) and the last package written.
    pub(super) feedback: Option<super::feedback::Store>,
    pub feedback_last: Option<Result<PathBuf, String>>,
    /// Keys page: waiting for a key chord (false) or pad button (true) to bind.
    capture: Option<(super::hotkeys::Hot, bool)>,
    /// Keys page keymap (#16): C64 target waiting for the PC key to put it on.
    map_capture: Option<String>,
    /// Keymap picture: the clicked C64 key gets SHIFT added.
    map_shift: bool,
    /// The start hotkey card shows until then (or until the overlay opens).
    hints_until: Option<std::time::Instant>,
    menu: menu::Menu,
    browser: FileBrowser,
    prompt: Option<Prompt>,
    /// The write-back prompt is up as a menu dialog.
    prompt_shown: bool,
    /// Drive whose directory the drive page shows.
    list_dev: u8,
    /// The file, state and hotkey a popup was opened for.
    pop_path: Option<PathBuf>,
    pop_state: Option<String>,
    hot_menu: Option<super::hotkeys::Hot>,
    /// Pad test on a pad page: (pad, last pad input). While it runs the pad
    /// drives only the test picture, not the menu.
    pub(super) pad_test: Option<(usize, std::time::Instant)>,
    /// Character ROM of the running machine and its texture (directory lists).
    charset_rom: Option<Box<[u8; 0x1000]>>,
    charset: Option<egui::TextureHandle>,
    /// A binding capture just ended (its key must not act in the menu).
    capture_ended: bool,
    /// Letters typed in the file list (jump to the first match).
    type_ahead: (String, Option<std::time::Instant>),
    actions: Vec<Action>,
    /// MUSIC tab: jukebox, library, playlist (#43).
    pub(super) music: music::Music,
    /// Playlist entry a popup asks about.
    music_pick: Option<usize>,
    /// Music visuals (#45).
    visuals: super::visuals::Visuals,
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
            music: Default::default(),
            music_pick: None,
            visuals: Default::default(),
            update: UpdateView::default(),
            capture: None,
            map_capture: None,
            map_shift: false,
            hints_until: Some(std::time::Instant::now() + HINTS_TIME),
            menu: menu::Menu::new(),
            browser: FileBrowser::new(start, &MEDIA_EXT),
            prompt: None,
            prompt_shown: false,
            list_dev: 8,
            pop_path: None,
            pop_state: None,
            hot_menu: None,
            type_ahead: (String::new(), None),
            capture_ended: false,
            pad_test: None,
            feedback: None,
            feedback_last: None,
            charset_rom: None,
            charset: None,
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
        // The key that ended the capture reached egui too: not a menu step.
        self.capture_ended = true;
    }

    /// Show this menu tab (the `gui` MCP tool).
    pub fn set_tab(&mut self, t: menu::Tab) {
        self.menu.tab = t;
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.browser.refresh();
        }
    }

    /// The character ROM of the loaded ROM set (the C64's own glyphs for
    /// directory listings; never shipped, read from the user's ROMs).
    pub fn set_charset(&mut self, rom: &[u8; 0x1000]) {
        self.charset_rom = Some(Box::new(*rom));
        self.charset = None;
    }

    /// Texture of the upper case / graphics set: 16 × 16 glyphs of 8 × 8, white
    /// on transparent (tinted when drawn).
    fn charset_texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureId> {
        if self.charset.is_none() {
            let rom = self.charset_rom.as_ref()?;
            let mut img = egui::ColorImage::filled([128, 128], Color32::TRANSPARENT);
            for code in 0..256usize {
                for row in 0..8 {
                    let bits = rom[code * 8 + row];
                    for col in 0..8 {
                        if bits & (0x80 >> col) != 0 {
                            let (x, y) = ((code % 16) * 8 + col, (code / 16) * 8 + row);
                            img.pixels[y * 128 + x] = Color32::WHITE;
                        }
                    }
                }
            }
            self.charset =
                Some(ctx.load_texture("c64-charset", img, egui::TextureOptions::NEAREST));
        }
        self.charset.as_ref().map(|t| t.id())
    }

    /// A pad step for the menu.
    pub fn nav(&mut self, n: menu::Nav) {
        self.menu.push(n);
    }

    /// The pad test runs: pad input stays out of the menu. `input` = the pad was
    /// used this frame (keeps the test alive).
    pub fn pad_testing(&mut self, input: bool) -> bool {
        match &mut self.pad_test {
            Some((_, t)) if input => {
                *t = std::time::Instant::now();
                true
            }
            Some(_) => true,
            None => false,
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
        self.menu.go(menu::Tab::Media, menu::Sub::Top);
        self.open = true;
        None
    }

    /// Open the menu at pad 1's mapping (keys on pad buttons, #132 keyboard games).
    pub fn show_pad_page(&mut self) {
        self.menu.go(menu::Tab::Input, menu::Sub::Pad(0));
        self.open = true;
    }

    /// Load a saved state (asks first about changed disks and flash it replaces).
    pub fn request_load_state(&mut self, st: &Status, which: super::states::Which) {
        self.guarded(st, &[8, 9], true, true, Pending::Emu(Cmd::LoadState(which)));
    }

    /// A short notice in the picture.
    pub(super) fn shared_notice(&mut self, msg: String) {
        self.actions.push(Action::Notice(msg));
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
        self.music_tick(cfg, v);
        if self.music.working() {
            // Scan or download in the background: show its progress.
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        if cfg.video.status_line && !self.open {
            status_line(ctx, cfg, v);
        }
        if cfg.music.visuals && !self.open && v.status.tune.is_some() && !v.paused {
            let dt = ctx.input(|i| i.stable_dt);
            self.visuals.update(&v.status.sid, v.status.sid.clock, dt);
            let pic = v.picture.intersect(ctx.content_rect());
            let p = ctx
                .layer_painter(egui::LayerId::new(
                    egui::Order::Background,
                    egui::Id::unique("visuals"),
                ))
                .with_clip_rect(pic);
            self.visuals.paint(&p, pic, &v.status.sid);
        }
        if cfg.music.mini && !self.open {
            self.mini_player(ctx, v);
        }
        if self.open {
            self.menu_frame(ctx, cfg, v);
        } else if let Some(pos) = ctx.input(|i| i.pointer.hover_pos())
            && pos.y < 36.0
        {
            // Mouse at the top edge: a handle that opens the menu.
            let key = cfg
                .hotkeys
                .chords(super::hotkeys::Hot::Menu)
                .first()
                .cloned()
                .unwrap_or_default();
            egui::Area::new(egui::Id::unique("menu-handle"))
                .anchor(Align2::CENTER_TOP, [0.0, 6.0])
                .show(ctx, |ui| {
                    let b = egui::Button::new(
                        RichText::new(format!(" MENU  {key} "))
                            .font(egui::FontId::new(14.0, menu::body_family()))
                            .color(th::screen()),
                    )
                    .fill(th::label())
                    .corner_radius(0);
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
        if !v.telemetry.is_empty() && !v.setup && !self.open {
            telemetry_box(ctx, v.telemetry);
        }
        if !v.hitboxes.is_empty() && !self.open {
            hitboxes(ctx, v);
        }
        if let Some(tr) = &v.scope
            && !self.open
        {
            scope(ctx, v.picture, tr);
        }
        if let Some(b) = &v.spectrum
            && !self.open
        {
            spectrum(ctx, v.picture, b);
        }
        self.start_hints(ctx, cfg, v);
        std::mem::take(&mut self.actions)
    }

    /// The menu (M24): tabs, pages, the write-back prompt as a dialog.
    fn menu_frame(&mut self, ctx: &egui::Context, cfg: &mut Config, v: &View) {
        self.prompt_dialog();
        let status = format!(
            "{}  {:.0} %  {:.0} fps",
            v.status.model.preset_label(),
            v.speed,
            v.fps
        );
        let charset = self.charset_texture(ctx);
        let mut menu = std::mem::take(&mut self.menu);
        menu.charset = charset;
        // Binding capture: the next key/button belongs to the binding.
        let blocked = self.capture.is_some()
            || self.map_capture.is_some()
            || std::mem::take(&mut self.capture_ended);
        let out = menu::frame(&mut menu, ctx, &status, blocked, |r, menu| match menu.tab {
            menu::Tab::Media => self.tab_media(r, menu, cfg, v),
            menu::Tab::Music => self.tab_music(r, menu, cfg, v),
            menu::Tab::Machine => self.tab_machine(r, menu, cfg, v),
            menu::Tab::Video => self.tab_video(r, menu, cfg, v),
            menu::Tab::Audio => self.tab_audio(r, menu, cfg, v),
            menu::Tab::Input => self.tab_input(r, menu, cfg, v),
            menu::Tab::States => self.tab_states(r, menu, cfg, v),
            menu::Tab::System => self.tab_system(r, menu, cfg, v),
        });
        self.menu = menu;
        if out.close && self.prompt.is_none() {
            self.open = false;
        }
    }

    /// Show the write-back prompt as a menu dialog; act on the choice.
    fn prompt_dialog(&mut self) {
        let Some(p) = &self.prompt else {
            self.prompt_shown = false;
            return;
        };
        let can_save = p.devs.iter().all(|(_, p)| p.is_some())
            && p.cart.as_ref().is_none_or(|c| c.is_some())
            && p.tape.as_ref().is_none_or(|t| t.is_some());
        let mut items = Vec::new();
        if can_save {
            items.push("Save the changes".to_string());
        }
        items.push("Throw them away".to_string());
        items.push("Cancel".to_string());
        if let Some(i) = self.menu.chosen("writeback") {
            let save = can_save && i == 0;
            let discard = i == items.len() - 2;
            self.prompt_shown = false;
            if !(save || discard) {
                self.prompt = None;
                return;
            }
            let p = self.prompt.take().expect("prompt");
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
            return;
        }
        if self.prompt_shown && !self.menu.has_popup() {
            // Closed with ESC / B / a click outside.
            self.prompt = None;
            self.prompt_shown = false;
            return;
        }
        if !self.prompt_shown {
            let name = |path: &Option<PathBuf>| {
                path.as_deref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "(no file)".into())
            };
            let mut lines = Vec::new();
            for (dev, path) in &p.devs {
                lines.push(format!("Drive {dev}: {}", name(path)));
            }
            if let Some(path) = &p.cart {
                lines.push(format!("Cartridge flash: {}", name(path)));
            }
            if let Some(path) = &p.tape {
                lines.push(format!("Tape recording: {}", name(path)));
            }
            self.menu
                .dialog("writeback", "UNSAVED CHANGES", lines, items);
            self.prompt_shown = true;
        }
    }

    /// The card shown after start (menu look, M24): system-check problems
    /// (always) and the hotkeys (opt-out in the card and in INPUT → Hotkeys).
    fn start_hints(&mut self, ctx: &egui::Context, cfg: &mut Config, v: &View) {
        use super::syscheck::Level;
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
        let issues: Vec<_> = v.checks.iter().filter(|c| c.level != Level::Ok).collect();
        // Demo mode: never the card (it swallowed keys in a scripted show).
        if super::demo() || (!cfg.ui.start_hints && issues.is_empty()) {
            self.hints_until = None;
            return;
        }
        let bottom = if cfg.video.status_line {
            ctx.content_rect().max.y - v.picture.max.y + STATUS_H
        } else {
            0.0
        } + 12.0;
        let m = menu::Metrics::card(ctx.content_rect(), ctx.pixels_per_point());
        let body = egui::FontId::new(m.body, menu::body_family());
        let title = egui::FontId::new(m.title, menu::title_family());
        let text = |t: &str, c: Color32| RichText::new(t).font(body.clone()).color(c);
        let mut close = false;
        egui::Area::new(egui::Id::unique("start-hints"))
            .anchor(Align2::RIGHT_BOTTOM, [-12.0, -bottom])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(th::screen())
                    .stroke(Stroke::new(m.title / 4.0, th::border()))
                    .inner_margin(Margin::same((m.ch * 2.0) as i8))
                    .show(ui, |ui| {
                        ui.set_max_width(m.ch * 52.0);
                        ui.spacing_mut().item_spacing = Vec2::new(m.ch, m.body * 0.35);
                        let heading = |ui: &mut egui::Ui, t: &str| {
                            ui.label(RichText::new(t).font(title.clone()).color(th::section()));
                            ui.add_space(m.body * 0.3);
                        };
                        if !issues.is_empty() {
                            heading(ui, "SYSTEM CHECK");
                            for c in &issues {
                                let color = match c.level {
                                    Level::Ok => th::text(),
                                    Level::Warn => th::warn(),
                                    Level::Bad => th::bad(),
                                };
                                ui.horizontal_top(|ui| {
                                    // Square LED on the first text line.
                                    let led = m.body * 0.6;
                                    let (r, _) = ui.allocate_exact_size(
                                        Vec2::new(led, m.body * 1.2),
                                        egui::Sense::hover(),
                                    );
                                    let r = egui::Rect::from_center_size(
                                        egui::pos2(r.center().x, r.top() + m.body * 0.6),
                                        Vec2::splat(led),
                                    );
                                    ui.painter().rect_filled(r, 0.0, color);
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(m.ch * 8.0, m.body * 1.2),
                                        egui::Layout::left_to_right(egui::Align::Min),
                                        |ui| {
                                            ui.set_min_width(m.ch * 8.0);
                                            ui.label(text(c.what, th::label()));
                                        },
                                    );
                                    ui.vertical(|ui| {
                                        ui.label(text(&c.detail, th::text()));
                                        if let Some(a) = c.advice {
                                            ui.label(text(&format!("→ {a}"), color));
                                        }
                                        if c.fetch_roms
                                            && ui
                                                .button(text("Download ROMs", th::text()))
                                                .clicked()
                                        {
                                            self.actions.push(Action::FetchRoms);
                                        }
                                    });
                                });
                            }
                            ui.add_space(m.body * 0.6);
                        }
                        if cfg.ui.start_hints {
                            heading(ui, "HOTKEYS");
                            use super::hotkeys::Hot;
                            egui::Grid::new("start-hot")
                                .num_columns(2)
                                .spacing([m.ch * 2.0, m.body * 0.2])
                                .show(ui, |ui| {
                                    for h in [
                                        Hot::Menu,
                                        Hot::Warp,
                                        Hot::Fullscreen,
                                        Hot::SwapPorts,
                                        Hot::Reset,
                                        Hot::Paste,
                                        Hot::Pause,
                                    ] {
                                        let k = cfg.hotkeys.chords(h).join(" / ");
                                        if k.is_empty() {
                                            continue;
                                        }
                                        ui.label(text(&k, th::text()));
                                        ui.label(text(h.label(), th::label()));
                                        ui.end_row();
                                    }
                                });
                            ui.add_space(m.body * 0.6);
                        }
                        ui.horizontal(|ui| {
                            let on = if cfg.ui.start_hints { "On" } else { "Off" };
                            if ui
                                .add(
                                    egui::Button::new(text(
                                        &format!("Hotkeys at start  < {on} >"),
                                        th::text(),
                                    ))
                                    .frame(false),
                                )
                                .clicked()
                            {
                                cfg.ui.start_hints = !cfg.ui.start_hints;
                                self.actions.push(Action::Config);
                            }
                            ui.add_space(m.ch * 2.0);
                            if ui
                                .add(
                                    egui::Button::new(text(" OK ", th::screen())).fill(th::label()),
                                )
                                .clicked()
                            {
                                close = true;
                            }
                        });
                    });
            });
        if close {
            self.hints_until = None;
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
        self.list_dev = dev;
        self.guarded(st, &[dev], false, false, Pending::Emu(Cmd::Insert(dev, p)));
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

fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(px(text.to_string(), 14.0).color(th::text()))
        .fill(th::line())
        .stroke(Stroke::new(1.0, th::label()))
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
/// Sprite hitboxes (#94): a frame in the sprite's colour of the layer map, its
/// number at the top left.
fn hitboxes(ctx: &egui::Context, v: &View) {
    let p = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::unique("hitboxes"),
    ));
    let p = p.with_clip_rect(v.picture);
    for &(n, r) in v.hitboxes {
        let [cr, cg, cb] = crate::screenshot::LAYER_PALETTE[8 + (n as usize & 7)];
        let c = Color32::from_rgb(cr, cg, cb);
        p.rect_stroke(r, 0.0, egui::Stroke::new(1.5, c), egui::StrokeKind::Outside);
        p.text(
            r.left_top() + egui::vec2(1.0, -1.0),
            Align2::LEFT_BOTTOM,
            n.to_string(),
            egui::FontId::monospace(11.0),
            c,
        );
    }
}

/// Samples shown per oscilloscope trace (≈ 17 ms at 48 kHz: a few periods of a
/// bass note, many of a lead).
const SCOPE_WINDOW: usize = 800;

/// Start of the shown window: the latest rising zero crossing that still leaves a
/// whole window behind it, so periodic signals stand still.
pub(crate) fn scope_trigger(t: &[i16], window: usize) -> usize {
    let last = t.len().saturating_sub(window);
    (1..=last)
        .rev()
        .take(window)
        .find(|&i| t[i - 1] < 0 && t[i] >= 0)
        .unwrap_or(last)
}

/// SID oscilloscope (#39): four traces at the bottom right of the picture.
fn scope(ctx: &egui::Context, picture: egui::Rect, tr: &[Vec<i16>; 4]) {
    const COLORS: [Color32; 4] = [
        Color32::from_rgb(0x9A, 0xE2, 0x9B),
        Color32::from_rgb(0x6C, 0x9E, 0xFF),
        Color32::from_rgb(0xED, 0xF1, 0x71),
        Color32::from_rgb(0xF0, 0xF0, 0xF0),
    ];
    const LABELS: [&str; 4] = ["1", "2", "3", "Σ"];
    let (w, row) = (280.0f32.min(picture.width() * 0.45), 46.0);
    let h = row * 4.0 + 8.0;
    let rect = egui::Rect::from_min_size(
        picture.right_bottom() - egui::vec2(w + 12.0, h + 34.0),
        egui::vec2(w, h),
    );
    let p = ctx
        .layer_painter(egui::LayerId::new(
            // Above the music visuals (#45).
            egui::Order::Middle,
            egui::Id::unique("scope"),
        ))
        .with_clip_rect(rect);
    p.rect_filled(rect, 6.0, Color32::from_black_alpha(170));
    for (n, t) in tr.iter().enumerate() {
        let top = rect.top() + 4.0 + n as f32 * row;
        let mid = top + row / 2.0;
        let x0 = rect.left() + 18.0;
        let span = rect.right() - 6.0 - x0;
        p.line_segment(
            [egui::pos2(x0, mid), egui::pos2(x0 + span, mid)],
            egui::Stroke::new(1.0, Color32::from_white_alpha(28)),
        );
        p.text(
            egui::pos2(rect.left() + 6.0, mid),
            Align2::LEFT_CENTER,
            LABELS[n],
            egui::FontId::monospace(11.0),
            COLORS[n],
        );
        if t.len() < 2 {
            continue;
        }
        let start = scope_trigger(t, SCOPE_WINDOW);
        let win = &t[start..t.len().min(start + SCOPE_WINDOW)];
        // Voices use their full range; the mix is scaled to its own peak.
        let full = if n == 3 {
            win.iter()
                .map(|&x| (x as i32).abs())
                .max()
                .unwrap_or(0)
                .max(1600) as f32
        } else {
            32768.0
        };
        let amp = row / 2.0 - 3.0;
        let pts: Vec<egui::Pos2> = win
            .iter()
            .enumerate()
            .map(|(i, &x)| {
                egui::pos2(
                    x0 + i as f32 * span / (SCOPE_WINDOW - 1) as f32,
                    mid - x as f32 / full * amp,
                )
            })
            .collect();
        p.add(egui::Shape::line(pts, egui::Stroke::new(1.3, COLORS[n])));
    }
}

/// Spectrum display (#40): bars at the bottom left of the picture, 40 Hz – 16 kHz.
fn spectrum(ctx: &egui::Context, picture: egui::Rect, b: &[f32; super::spectrum::BANDS]) {
    let (w, h) = (280.0f32.min(picture.width() * 0.45), 120.0);
    let rect = egui::Rect::from_min_size(
        picture.left_bottom() + egui::vec2(12.0, -(h + 34.0)),
        egui::vec2(w, h),
    );
    let p = ctx
        .layer_painter(egui::LayerId::new(
            // Above the music visuals (#45).
            egui::Order::Middle,
            egui::Id::unique("spectrum"),
        ))
        .with_clip_rect(rect);
    p.rect_filled(rect, 6.0, Color32::from_black_alpha(170));
    let inner = rect.shrink2(egui::vec2(6.0, 6.0));
    let bw = inner.width() / b.len() as f32;
    for (i, &v) in b.iter().enumerate() {
        if v <= 0.0 {
            continue;
        }
        let x = inner.left() + i as f32 * bw;
        let top = inner.bottom() - v * inner.height();
        // Low bands green, mids yellow, highs red-orange (like the scope's voices).
        let t = i as f32 / (b.len() - 1) as f32;
        let c = if t < 0.5 {
            lerp_color(
                Color32::from_rgb(0x9A, 0xE2, 0x9B),
                Color32::from_rgb(0xED, 0xF1, 0x71),
                t * 2.0,
            )
        } else {
            lerp_color(
                Color32::from_rgb(0xED, 0xF1, 0x71),
                Color32::from_rgb(0xF0, 0x8A, 0x5D),
                t * 2.0 - 1.0,
            )
        };
        p.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x + 0.5, top),
                egui::pos2(x + bw - 0.5, inner.bottom()),
            ),
            0.0,
            c,
        );
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// On-screen display at the top left of the picture: warp/pause badges and the
/// current message (fades out). Not interactable, also in fullscreen.
fn osd(ctx: &egui::Context, v: &View) {
    let msg = v.message;
    let rec = v.status.recording;
    if !v.warp && !v.paused && msg.is_none() && rec.is_none() {
        return;
    }
    let alpha = v.message_left.clamp(0.0, 1.0);
    egui::Area::new(egui::Id::unique("osd"))
        .anchor(Align2::LEFT_TOP, [12.0, 12.0])
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                let badge = |ui: &mut egui::Ui, text: &str, fill: Color32, ink: Color32| {
                    Frame::new()
                        .fill(fill)
                        .inner_margin(Margin::symmetric(8, 3))
                        .show(ui, |ui| ui.label(px(text, 14.0).color(ink)));
                };
                if let Some(secs) = rec {
                    let s = secs as u64;
                    let text = if v.warp {
                        "● REC (warp skipped)".to_string()
                    } else {
                        format!("● REC {}:{:02}", s / 60, s % 60)
                    };
                    badge(ui, &text, Color32::from_rgb(170, 30, 30), Color32::WHITE);
                }
                if v.paused {
                    badge(ui, "PAUSED", Color32::from_rgb(136, 57, 50), Color32::WHITE);
                } else if v.warp {
                    badge(ui, "WARP", th::label(), th::screen());
                }
                if let Some(m) = msg {
                    Frame::new()
                        .fill(th::fade(th::screen(), alpha * 230.0 / 255.0))
                        .inner_margin(Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.set_max_width(ctx.content_rect().width() * 0.7);
                            ui.label(
                                RichText::new(m)
                                    .size(13.0)
                                    .color(th::fade(th::text(), alpha)),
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
                .fill(th::fade(th::screen(), 220.0 / 255.0))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    for l in lines {
                        ui.label(RichText::new(l).monospace().size(12.0).color(th::text()));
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
                .fill(th::status_bg())
                .inner_margin(Margin::symmetric(12, 3))
                .show(ui, |ui| {
                    ui.set_width(width - 24.0);
                    ui.set_height(STATUS_H - 6.0);
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let f = |t: String| px(t, 14.0).color(th::status_text());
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
                        if let Some(w) = v.status.wic64.as_ref().filter(|w| w.active) {
                            led(ui, 1.0, 8.0);
                            let host: String =
                                w.host.as_deref().unwrap_or("").chars().take(32).collect();
                            ui.label(f(format!("WiC64 {host}")));
                            ui.add_space(10.0);
                        }
                        if let Some(m) = v.message.filter(|_| !cfg.video.osd) {
                            ui.add(
                                egui::Label::new(RichText::new(m).color(th::warn()).size(12.0))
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
    // The running program's port (#132) wins over the setting.
    let port_of = |n: usize| match v.status.pad_port {
        Some(p) if n == 0 => p,
        Some(p) => 1 - p,
        None => super::pads::port_of_pad(n, cfg.input.swap_ports),
    };
    let mut parts: Vec<String> = Vec::new();
    for n in 0..v.pads.len().min(2) {
        if port_of(n) == port {
            parts.push(format!("pad {}", n + 1));
        }
    }
    if cfg.input.numpad_joystick && port_of(0) == port {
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
        DriveMode::True1541 => match &d.live {
            // Real time: the emulated head, the real one, writes on their way.
            Some(l) if l.live && l.inserted => {
                let real = l
                    .real_head
                    .map_or("–".into(), crate::gw::write::track_label);
                let w = if l.writes_pending > 0 {
                    format!(" w{}", l.writes_pending)
                } else {
                    String::new()
                };
                format!("{dev}: T{:.1} real T{real}{w}", d.track())
            }
            _ => format!("{dev}: T{:.1}", d.track()),
        },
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

/// Drive roots to offer above a drive's root folder (Windows: the existing drive
/// letters as `C:\`; elsewhere none – `/` is the top).
pub fn drives() -> Vec<String> {
    if cfg!(windows) {
        (b'A'..=b'Z')
            .map(|l| format!("{}:\\", l as char))
            .filter(|d| Path::new(d).exists())
            .collect()
    } else {
        Vec::new()
    }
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

    /// The drive list (Windows): shown as an empty path above the drive roots.
    pub fn at_drives(&self) -> bool {
        self.dir.as_os_str().is_empty()
    }

    /// The folder above: the parent, or on Windows the drive list above a drive's
    /// root (`C:\` has no parent – testers could not leave C:).
    pub fn up(&self) -> Option<PathBuf> {
        if self.at_drives() {
            return None;
        }
        match self.dir.parent() {
            Some(p) => Some(p.to_path_buf()),
            None if !drives().is_empty() => Some(PathBuf::new()),
            None => None,
        }
    }

    /// What the path line shows.
    pub fn title(&self) -> String {
        if self.at_drives() {
            "Drives".into()
        } else {
            super::show_path(&self.dir)
        }
    }

    pub fn refresh(&mut self) {
        self.entries.clear();
        self.selected = None;
        self.extracted = None;
        self.error = None;
        if self.at_drives() {
            self.entries = drives().into_iter().map(|d| (d, Entry::Dir)).collect();
            return;
        }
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
            _ if self.at_drives() => None,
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
                && let Some(p) = self.up()
            {
                go = Some(p);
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
            ui.add(egui::Label::new(RichText::new(self.title()).monospace()).truncate());
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Filter").color(th::section()));
            ui.add(egui::TextEdit::singleline(&mut self.filter).desired_width(180.0));
            if self.dirs_pickable {
                ui.label(
                    RichText::new("no selection = this folder")
                        .color(th::section())
                        .small(),
                );
            }
        });
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(th::warn()));
        }
        let filter = self.filter.to_lowercase();
        let inside = self.in_archive();
        Frame::new()
            .fill(th::deep())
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
                                Entry::Dir => RichText::new(format!("{name}/")).color(th::label()),
                                Entry::Archive => {
                                    RichText::new(format!("{name} ▸")).color(th::label())
                                }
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
            th::screen(),
        );
        egui::Modal::new(egui::Id::unique("roms")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(px("C64 ROMs needed", 20.0).color(th::text()));
            ui.label(format!("No usable ROM set in {}.", self.dir.display()));
            ui.label(RichText::new(&self.error).color(th::section()).small());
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

#[cfg(test)]
mod tests {
    use super::scope_trigger;

    #[test]
    fn scope_trigger_finds_the_latest_rising_crossing_with_a_full_window() {
        // Square wave, period 100: rises at 50, 150, 250 …
        let t: Vec<i16> = (0..1000)
            .map(|i| if i % 100 < 50 { -100 } else { 100 })
            .collect();
        let s = scope_trigger(&t, 300);
        assert_eq!(s, 650);
        assert!(s + 300 <= t.len());
        // No crossing: the newest window.
        assert_eq!(scope_trigger(&[5; 500], 300), 200);
        assert_eq!(scope_trigger(&[1, 2], 300), 0);
    }
}
