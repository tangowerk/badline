//! Menu framework (M24, #152): the overlay is a C64 screen – blue on a light
//! blue border, Press Start 2P for titles and tabs, Departure Mono for the rows
//! (both OFL, `assets/fonts`). Every setting is one row: label left, value right,
//! `< value >` when ←/→ change it. One focus model for all input devices:
//! keyboard (arrows, RETURN, ESC, TAB), gamepad (d-pad/stick, A, B, X, LB/RB –
//! fed in by the app as [`Nav`] events) and mouse (hover focuses, click acts,
//! right click = more). The focused row's help shows at the bottom.

use crate::gui::theme as th;
use std::time::{Duration, Instant};

use egui::{Align, Align2, Color32, FontFamily, FontId, Rect, Sense, Vec2, pos2, vec2};

pub fn title_family() -> FontFamily {
    FontFamily::Name("c64title".into())
}

pub fn body_family() -> FontFamily {
    FontFamily::Name("c64body".into())
}

/// One navigation step, from any input device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    Left,
    Right,
    /// RETURN / A / click.
    Accept,
    /// ESC / B: close the popup, leave the sub-page, close the menu.
    Back,
    /// X / right click: more actions for the focused row.
    More,
    PrevTab,
    NextTab,
    PageUp,
    PageDown,
    Home,
    End,
}

/// The input device used last (button hints in the footer).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Device {
    #[default]
    Keyboard,
    Pad,
    Mouse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Media,
    Music,
    Machine,
    Video,
    Audio,
    Input,
    States,
    System,
}

impl Tab {
    pub const ALL: [Tab; 8] = [
        Tab::Media,
        Tab::Music,
        Tab::Machine,
        Tab::Video,
        Tab::Audio,
        Tab::Input,
        Tab::States,
        Tab::System,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Media => "MEDIA",
            Tab::Music => "MUSIC",
            Tab::Machine => "MACHINE",
            Tab::Video => "VIDEO",
            Tab::Audio => "AUDIO",
            Tab::Input => "INPUT",
            Tab::States => "STATES",
            Tab::System => "SYSTEM",
        }
    }

    fn index(self) -> usize {
        Tab::ALL.iter().position(|&t| t == self).unwrap_or(0)
    }

    fn step(self, d: isize) -> Tab {
        let n = Tab::ALL.len() as isize;
        Tab::ALL[(self.index() as isize + d).rem_euclid(n) as usize]
    }
}

/// A sub-page inside a tab (the stack's bottom is always `Top`).
#[derive(Clone, Debug, PartialEq)]
pub enum Sub {
    Top,
    /// Drive #8/#9: disk, mode, write protect, contents.
    Drive(u8),
    Tape,
    Cart,
    /// File browser that inserts into this drive (8/9) or the datasette (1).
    Pick(u8),
    PhoneBook,
    /// One phone book entry (index).
    Phone(usize),
    Hotkeys,
    Keymap,
    /// Mapping of connected pad n (#15).
    Pad(usize),
    /// Tester feedback: topic list, one topic (index).
    Feedback,
    Topic(usize),
    /// Note of a saved state (id).
    Note(String),
    /// Third-party licenses (SYSTEM).
    Licenses,
    /// The running program as auto detection knows it (MEDIA, #132).
    Medium,
    /// MUSIC (#43): composer letters (`None`) or the groups under one letter.
    Composers(Option<char>),
    /// MUSIC: the tunes of one composer/folder.
    Group(String),
    /// MUSIC: the playlist.
    Playlist,
}

#[derive(Clone, Debug)]
struct Level {
    sub: Sub,
    focus: usize,
}

/// A small list of choices over the page (X / right click on a row).
#[derive(Clone, Debug)]
pub struct Popup {
    pub title: String,
    /// Text under the title (dialogs).
    pub lines: Vec<String>,
    pub items: Vec<String>,
    /// What the page asked about; handed back with the choice.
    pub tag: String,
    focus: usize,
}

/// Text being edited in a row.
#[derive(Clone, Debug)]
struct Edit {
    id: egui::Id,
    text: String,
    started: bool,
}

/// Menu state that lives across frames.
pub struct Menu {
    pub tab: Tab,
    stacks: Vec<Vec<Level>>,
    pub device: Device,
    /// Events from the gamepad (the app maps buttons and the stick).
    queue: Vec<Nav>,
    popup: Option<Popup>,
    popup_result: Option<(String, usize)>,
    edit: Option<Edit>,
    /// Picture settings show the picture for a moment after a change.
    peek_until: Option<Instant>,
    /// Scroll the focused row into view on the next frame.
    scroll: bool,
    /// Letters typed this frame (type-ahead in lists).
    pub typed: String,
    /// The C64 character set (upper case / graphics, 16 × 16 glyphs) from the
    /// loaded character ROM, for directory listings.
    pub charset: Option<egui::TextureId>,
}

impl Default for Menu {
    fn default() -> Self {
        Menu::new()
    }
}

impl Menu {
    pub fn new() -> Menu {
        Menu {
            tab: Tab::Media,
            stacks: Tab::ALL
                .iter()
                .map(|_| {
                    vec![Level {
                        sub: Sub::Top,
                        focus: 0,
                    }]
                })
                .collect(),
            device: Device::Keyboard,
            queue: Vec::new(),
            popup: None,
            popup_result: None,
            edit: None,
            peek_until: None,
            scroll: false,
            typed: String::new(),
            charset: None,
        }
    }

    /// A gamepad step (the app calls this only while the menu is open).
    pub fn push(&mut self, n: Nav) {
        self.queue.push(n);
        self.device = Device::Pad;
        self.peek_until = None;
    }

    fn stack(&mut self) -> &mut Vec<Level> {
        &mut self.stacks[self.tab.index()]
    }

    fn level(&self) -> &Level {
        self.stacks[self.tab.index()]
            .last()
            .expect("stack never empty")
    }

    fn level_mut(&mut self) -> &mut Level {
        self.stack().last_mut().expect("stack never empty")
    }

    pub fn sub(&self) -> Sub {
        self.level().sub.clone()
    }

    /// Open a sub-page of the current tab.
    pub fn open(&mut self, sub: Sub) {
        self.stack().push(Level { sub, focus: 0 });
        self.scroll = true;
    }

    /// Leave the current sub-page (no-op at the top).
    pub fn close_sub(&mut self) {
        if self.stack().len() > 1 {
            self.stack().pop();
            self.scroll = true;
        }
    }

    /// Show `tab` at `sub` (its stack becomes top + sub).
    pub fn go(&mut self, tab: Tab, sub: Sub) {
        self.tab = tab;
        self.stack().truncate(1);
        if sub != Sub::Top {
            self.open(sub);
        }
    }

    pub fn set_focus(&mut self, i: usize) {
        self.level_mut().focus = i;
        self.scroll = true;
    }

    pub fn popup(&mut self, tag: &str, title: &str, items: Vec<String>) {
        self.dialog(tag, title, Vec::new(), items);
    }

    /// A popup with some lines of text above the choices.
    pub fn dialog(&mut self, tag: &str, title: &str, lines: Vec<String>, items: Vec<String>) {
        self.popup = Some(Popup {
            title: title.to_string(),
            lines,
            items,
            tag: tag.to_string(),
            focus: 0,
        });
    }

    /// The popup choice for `tag`, once.
    pub fn chosen(&mut self, tag: &str) -> Option<usize> {
        if self.popup_result.as_ref().is_some_and(|r| r.0 == tag) {
            return self.popup_result.take().map(|r| r.1);
        }
        None
    }

    pub fn has_popup(&self) -> bool {
        self.popup.is_some()
    }

    pub fn editing(&self) -> bool {
        self.edit.is_some()
    }

    pub fn peeking(&self) -> bool {
        self.peek_until.is_some_and(|t| Instant::now() < t)
    }

    /// Keyboard events of this frame (egui gets the keyboard while the menu is
    /// open) plus the queued pad steps. Keys the menu uses are taken out of egui's
    /// input so its own widgets don't react twice.
    fn collect(&mut self, ctx: &egui::Context) -> Vec<Nav> {
        let mut out = std::mem::take(&mut self.queue);
        self.typed.clear();
        if self.edit.is_some() {
            return out;
        }
        ctx.input_mut(|i| {
            if i.pointer.delta() != Vec2::ZERO || i.pointer.any_pressed() {
                self.device = Device::Mouse;
                self.peek_until = None;
            }
            let mut keep = Vec::new();
            for e in std::mem::take(&mut i.events) {
                match &e {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => {
                        use egui::Key as K;
                        let n = match key {
                            K::ArrowUp => Some(Nav::Up),
                            K::ArrowDown => Some(Nav::Down),
                            K::ArrowLeft => Some(Nav::Left),
                            K::ArrowRight => Some(Nav::Right),
                            K::Enter | K::Space => Some(Nav::Accept),
                            K::Escape | K::Backspace => Some(Nav::Back),
                            K::Tab if modifiers.shift => Some(Nav::PrevTab),
                            K::Tab => Some(Nav::NextTab),
                            K::PageUp => Some(Nav::PageUp),
                            K::PageDown => Some(Nav::PageDown),
                            K::Home => Some(Nav::Home),
                            K::End => Some(Nav::End),
                            K::Insert | K::Delete => Some(Nav::More),
                            _ => None,
                        };
                        match n {
                            Some(n) if !modifiers.alt && !modifiers.ctrl => {
                                out.push(n);
                                self.device = Device::Keyboard;
                                self.peek_until = self
                                    .peek_until
                                    .filter(|_| matches!(n, Nav::Left | Nav::Right | Nav::Accept));
                            }
                            _ => keep.push(e),
                        }
                    }
                    egui::Event::Text(t) => {
                        self.typed.extend(t.chars().filter(|c| c.is_alphanumeric()));
                    }
                    _ => keep.push(e),
                }
            }
            i.events = keep;
        });
        out
    }
}

/// What a row reports back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    None,
    Prev,
    Next,
    Accept,
    More,
    /// The mouse set a slider to this fraction.
    Set(f32),
}

/// How a row's value is drawn and which keys it takes.
enum Kind<'a> {
    /// `< value >`: ←/→ step, RETURN/click steps forward.
    Choice(&'a str),
    /// `< ■■■□□ text >`.
    Slider(f32, &'a str),
    /// Runs something on RETURN/click (value = optional status text).
    Action(&'a str),
    /// Opens a sub-page (value = summary).
    Go(&'a str),
    /// A list entry (file, state, phone book entry), optional thumbnail.
    Item(&'a str, Option<(egui::TextureId, Vec2)>),
    /// A line of C64 screen codes in the C64 character set (focusable or not);
    /// rows are exactly one character high, so graphics join up like on the C64.
    C64(&'a [u8], bool),
    /// Not focusable.
    Info(&'a str, Color32),
}

/// Sizes of one frame (points).
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    /// Body font size and the character advance.
    pub body: f32,
    pub ch: f32,
    pub title: f32,
    pub row: f32,
}

impl Metrics {
    /// One step smaller than the menu (cards over the running picture).
    pub fn card(screen: Rect, ppp: f32) -> Metrics {
        let m = Metrics::for_screen(screen, ppp);
        let k = (m.body * ppp / 11.0).round();
        if k <= 1.0 {
            return m;
        }
        let body = 11.0 * (k - 1.0) / ppp;
        Metrics {
            body,
            ch: body * 7.0 / 11.0,
            title: 8.0 * (k - 1.0) / ppp,
            row: body * 1.6,
        }
    }

    /// Whole pixel multiples of the fonts' design sizes (Departure Mono 11 px,
    /// Press Start 2P 8 px) so the pixel fonts stay crisp; the scale follows the
    /// window.
    pub fn for_screen(screen: Rect, ppp: f32) -> Metrics {
        let (w, h) = (screen.width() * ppp, screen.height() * ppp);
        let k = ((h / 420.0).round() as i32)
            .min((w / 520.0).floor() as i32)
            .clamp(1, 6) as f32;
        let body = 11.0 * k / ppp;
        Metrics {
            body,
            ch: body * 7.0 / 11.0,
            title: 8.0 * k / ppp,
            row: body * 1.6,
        }
    }
}

/// The rows of one page: immediate mode, one call per row.
pub struct Rows<'u> {
    pub ui: &'u mut egui::Ui,
    pub m: Metrics,
    focus: usize,
    count: usize,
    /// Steps for the focused row (←/→/RETURN/X).
    nav: Vec<Nav>,
    rects: Vec<Rect>,
    pointer_moved: bool,
    /// Rows take mouse input (not while a popup is open).
    mouse: bool,
    mouse_focus: Option<usize>,
    /// Help and the hint of the focused row.
    pub help: String,
    hint: Hint,
    /// Focused row's label and value (peek strip).
    focus_text: (String, String),
    /// The page changed a picture setting: show the picture for a moment.
    pub peek: bool,
    edit: &'u mut Option<Edit>,
    label_w: f32,
    /// Character set texture and the glyph size (whole pixels).
    c64: Option<(egui::TextureId, f32)>,
}

/// Footer hint of the focused row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Hint {
    #[default]
    None,
    Change,
    Run,
    Open,
    Edit,
    Item {
        more: bool,
    },
}

impl<'u> Rows<'u> {
    pub fn focused(&self) -> bool {
        self.count == self.focus
    }

    /// Index the next focusable row gets.
    pub fn next_index(&self) -> usize {
        self.count
    }

    fn take(&mut self, kinds: &[Nav]) -> Option<Nav> {
        let i = self.nav.iter().position(|n| kinds.contains(n))?;
        Some(self.nav.remove(i))
    }

    /// Section title (not focusable).
    pub fn section(&mut self, title: &str) {
        self.ui.add_space(self.m.row * 0.4);
        let (r, _) = self
            .ui
            .allocate_exact_size(vec2(self.ui.available_width(), self.m.row), Sense::hover());
        self.ui.painter().text(
            pos2(r.left() + self.m.ch * 0.5, r.center().y),
            Align2::LEFT_CENTER,
            title,
            FontId::new(self.m.title, title_family()),
            th::section(),
        );
    }

    /// A paragraph (not focusable), wrapped.
    pub fn note(&mut self, text: &str, color: Color32) {
        let w = self.ui.available_width() - self.m.ch;
        let galley = self.ui.painter().layout(
            text.to_string(),
            FontId::new(self.m.body, body_family()),
            color,
            w,
        );
        let (r, _) = self.ui.allocate_exact_size(
            vec2(
                self.ui.available_width(),
                galley.size().y + self.m.body * 0.5,
            ),
            Sense::hover(),
        );
        self.ui
            .painter()
            .galley(pos2(r.left() + self.m.ch * 0.5, r.top()), galley, color);
    }

    pub fn space(&mut self) {
        self.ui.add_space(self.m.row * 0.4);
    }

    /// The generic row.
    fn row(&mut self, label: &str, help: &str, kind: Kind, enabled: bool) -> Act {
        let m = self.m;
        let focusable = enabled && !matches!(kind, Kind::Info(..) | Kind::C64(_, false));
        let thumb_h = match &kind {
            Kind::Item(_, Some((_, s))) => s.y + m.body * 0.5,
            _ => 0.0,
        };
        let h = match (&kind, self.c64) {
            (Kind::C64(..), Some((_, side))) => side,
            _ => m.row.max(thumb_h),
        };
        let width = self.ui.available_width();
        let (rect, _) = self.ui.allocate_exact_size(vec2(width, h), Sense::hover());
        let index = self.count;
        let focused = focusable && index == self.focus;
        let mut act = Act::None;
        let vx = rect.left() + self.label_w;
        if focusable {
            self.count += 1;
            self.rects.push(rect);
            let id = self.ui.scope_id().with(("row", index));
            let sense = if self.mouse {
                Sense::click()
            } else {
                Sense::hover()
            };
            let r = self.ui.interact(rect, id, sense);
            if r.hovered() && self.pointer_moved && self.mouse {
                self.mouse_focus = Some(index);
            }
            if r.clicked() {
                self.mouse_focus = Some(index);
                let x = r.interact_pointer_pos().map_or(f32::MAX, |p| p.x);
                act = match &kind {
                    Kind::Slider(..) => {
                        let (bar, _) = slider_geometry(vx, m);
                        if x >= bar.0 && x <= bar.1 {
                            Act::Set(((x - bar.0) / (bar.1 - bar.0)).clamp(0.0, 1.0))
                        } else if x < bar.0 {
                            Act::Prev
                        } else {
                            Act::Next
                        }
                    }
                    Kind::Choice(_) if x < vx + m.ch * 2.0 && x >= vx - m.ch => Act::Prev,
                    Kind::Choice(_) => Act::Next,
                    _ => Act::Accept,
                };
            } else if r.secondary_clicked() {
                self.mouse_focus = Some(index);
                act = Act::More;
            }
            if focused && act == Act::None {
                act = match self.take(&[Nav::Left, Nav::Right, Nav::Accept, Nav::More]) {
                    Some(Nav::Left) if matches!(kind, Kind::Choice(_) | Kind::Slider(..)) => {
                        Act::Prev
                    }
                    Some(Nav::Right) if matches!(kind, Kind::Choice(_) | Kind::Slider(..)) => {
                        Act::Next
                    }
                    Some(Nav::Accept) if matches!(kind, Kind::Slider(..)) => Act::None,
                    Some(Nav::Accept) if matches!(kind, Kind::Choice(_)) => Act::Next,
                    Some(Nav::Accept) => Act::Accept,
                    Some(Nav::Right) if matches!(kind, Kind::Go(_)) => Act::Accept,
                    Some(Nav::More) => Act::More,
                    _ => Act::None,
                };
            }
        }
        let p = self.ui.painter().clone();
        if focused {
            p.rect_filled(rect, 0.0, th::label());
        }
        let (lc, vc) = if focused {
            (th::screen(), th::screen())
        } else if !enabled {
            (th::line(), th::line())
        } else {
            (th::label(), th::text())
        };
        let font = FontId::new(m.body, body_family());
        let y = rect.top() + m.row / 2.0;
        let lx = rect.left() + m.ch * 0.5;
        let text = |x: f32, s: &str, c: Color32| {
            p.text(pos2(x, y), Align2::LEFT_CENTER, s, font.clone(), c)
                .right()
        };
        let mut value_text = String::new();
        match &kind {
            Kind::Item(v, thumb) => {
                let mut x = lx;
                if let Some((tex, size)) = thumb {
                    let tr = Rect::from_min_size(pos2(lx, rect.top() + m.body * 0.25), *size);
                    p.image(
                        *tex,
                        tr,
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    x = tr.right() + m.ch;
                    // Name and value stacked next to the picture.
                    p.text(
                        pos2(x, rect.top() + m.body * 0.25),
                        Align2::LEFT_TOP,
                        label,
                        font.clone(),
                        if focused { th::screen() } else { th::text() },
                    );
                    let g = p.layout(v.to_string(), font.clone(), vc, rect.right() - x - m.ch);
                    p.galley(pos2(x, rect.top() + m.body * 1.6), g, vc);
                } else {
                    text(x, label, if focused { th::screen() } else { lc });
                    text(vx, v, vc);
                }
                value_text = v.to_string();
            }
            Kind::C64(codes, _) => {
                if let Some((tex, side)) = self.c64 {
                    let c = if focused { th::screen() } else { th::text() };
                    for (i, &code) in codes.iter().enumerate() {
                        let r = Rect::from_min_size(
                            pos2(lx + i as f32 * side, rect.top()),
                            vec2(side, side),
                        );
                        let uv = Rect::from_min_size(
                            pos2((code % 16) as f32 / 16.0, (code / 16) as f32 / 16.0),
                            vec2(1.0 / 16.0, 1.0 / 16.0),
                        );
                        p.image(tex, r, uv, c);
                    }
                }
            }
            _ => {
                text(lx, label, lc);
            }
        }
        match &kind {
            Kind::Choice(v) => {
                let r = text(vx, "<", vc);
                let r = text(r + m.ch, v, vc);
                text(r + m.ch, ">", vc);
                value_text = v.to_string();
            }
            Kind::Slider(frac, v) => {
                let ((b0, b1), cells) = slider_geometry(vx, m);
                text(vx, "<", vc);
                let cw = (b1 - b0) / cells as f32;
                let on = (frac.clamp(0.0, 1.0) * cells as f32).round() as usize;
                for c in 0..cells {
                    let r = Rect::from_min_size(
                        pos2(b0 + c as f32 * cw, y - m.body * 0.3),
                        vec2(cw - (m.body / 11.0).max(1.0), m.body * 0.6),
                    );
                    p.rect_filled(r, 0.0, if c < on { vc } else { th::line() });
                }
                let r = text(b1 + m.ch, v, vc);
                text(r + m.ch, ">", vc);
                value_text = v.to_string();
            }
            Kind::Action(v) | Kind::Info(v, _) if !v.is_empty() => {
                let c = match &kind {
                    Kind::Info(_, c) if !focused => *c,
                    _ => vc,
                };
                text(vx, v, c);
                value_text = v.to_string();
            }
            Kind::Go(v) => {
                let r = if v.is_empty() {
                    vx
                } else {
                    text(vx, v, vc) + m.ch
                };
                text(r, "→", vc);
                value_text = v.to_string();
            }
            _ => {}
        }
        if focused {
            self.help = help.to_string();
            self.focus_text = (label.to_string(), value_text);
            self.hint = match kind {
                Kind::Choice(_) | Kind::Slider(..) => Hint::Change,
                Kind::Action(_) => Hint::Run,
                Kind::Go(_) => Hint::Open,
                Kind::Item(..) | Kind::C64(..) => Hint::Item { more: false },
                Kind::Info(..) => Hint::None,
            };
        }
        act
    }

    /// `< value >` over `options`; returns the new index (wraps around).
    pub fn choice(
        &mut self,
        label: &str,
        help: &str,
        options: &[&str],
        cur: usize,
    ) -> Option<usize> {
        self.choice_on(label, help, options, cur, true)
    }

    pub fn choice_on(
        &mut self,
        label: &str,
        help: &str,
        options: &[&str],
        cur: usize,
        enabled: bool,
    ) -> Option<usize> {
        let n = options.len();
        let cur = cur.min(n.saturating_sub(1));
        match self.row(
            label,
            help,
            Kind::Choice(options.get(cur).copied().unwrap_or("")),
            enabled,
        ) {
            Act::Prev => Some((cur + n - 1) % n),
            Act::Next => Some((cur + 1) % n),
            _ => None,
        }
    }

    /// On/Off.
    pub fn toggle(&mut self, label: &str, help: &str, on: bool) -> Option<bool> {
        self.toggle_on(label, help, on, true)
    }

    pub fn toggle_on(&mut self, label: &str, help: &str, on: bool, enabled: bool) -> Option<bool> {
        self.choice_on(label, help, &["Off", "On"], on as usize, enabled)
            .map(|i| i == 1)
    }

    /// A bar from `min` to `max` in `step`s; `text` is the shown value.
    pub fn slider(
        &mut self,
        label: &str,
        help: &str,
        v: f32,
        (min, max, step): (f32, f32, f32),
        text: &str,
    ) -> Option<f32> {
        let frac = (v - min) / (max - min);
        let snap = |x: f32| ((x - min) / step).round() * step + min;
        match self.row(label, help, Kind::Slider(frac, text), true) {
            Act::Prev => Some(snap(v - step).max(min)),
            Act::Next => Some(snap(v + step).min(max)),
            Act::Set(f) => Some(snap(min + f * (max - min)).clamp(min, max)),
            _ => None,
        }
        .filter(|&n| n != v)
    }

    /// A row that does something (`value`: optional status).
    pub fn action(&mut self, label: &str, help: &str, value: &str) -> bool {
        self.action_on(label, help, value, true)
    }

    pub fn action_on(&mut self, label: &str, help: &str, value: &str, enabled: bool) -> bool {
        self.row(label, help, Kind::Action(value), enabled) == Act::Accept
    }

    /// A row that opens a sub-page (`summary` next to the arrow).
    pub fn go(&mut self, label: &str, help: &str, summary: &str) -> bool {
        self.row(label, help, Kind::Go(summary), true) == Act::Accept
    }

    /// Whether the C64 character set is there (`c64_line` draws nothing without).
    pub fn has_charset(&self) -> bool {
        self.c64.is_some()
    }

    /// A line in the C64 character set (screen codes); `label` = its text for the
    /// peek strip. Focusable lines act like list entries.
    pub fn c64_line(&mut self, codes: &[u8], label: &str, help: &str, focusable: bool) -> Act {
        self.row(label, help, Kind::C64(codes, focusable), true)
    }

    /// A list entry: Accept, More (when `more`) or nothing.
    pub fn item(&mut self, label: &str, value: &str, help: &str, more: bool) -> Act {
        self.item_thumb(label, value, help, more, None)
    }

    pub fn item_thumb(
        &mut self,
        label: &str,
        value: &str,
        help: &str,
        more: bool,
        thumb: Option<(egui::TextureId, Vec2)>,
    ) -> Act {
        let focused = self.focused();
        let a = self.row(label, help, Kind::Item(value, thumb), true);
        if focused {
            self.hint = Hint::Item { more };
        }
        if a == Act::More && !more {
            return Act::None;
        }
        a
    }

    /// Label + value, not focusable.
    pub fn info(&mut self, label: &str, value: &str) {
        self.row(label, "", Kind::Info(value, th::text()), true);
    }

    pub fn info_color(&mut self, label: &str, value: &str, color: Color32) {
        self.row(label, "", Kind::Info(value, color), true);
    }

    /// A text field: RETURN starts editing, RETURN keeps, ESC cancels. Returns
    /// true when `value` was changed.
    pub fn text(&mut self, label: &str, help: &str, value: &mut String, hint: &str) -> bool {
        let id = self.ui.scope_id().with(("edit", label, self.count));
        let editing = self.edit.as_ref().is_some_and(|e| e.id == id);
        if !editing {
            let shown = if value.is_empty() {
                hint
            } else {
                value.as_str()
            };
            let a = self.row(label, help, Kind::Action(shown), true);
            if self.focused_prev() {
                self.hint = Hint::Edit;
            }
            if a == Act::Accept {
                *self.edit = Some(Edit {
                    id,
                    text: value.clone(),
                    started: false,
                });
            }
            return false;
        }
        // Editing: a text edit where the value would be.
        let m = self.m;
        let width = self.ui.available_width();
        let (rect, _) = self
            .ui
            .allocate_exact_size(vec2(width, m.row), Sense::hover());
        self.count += 1;
        self.rects.push(rect);
        let p = self.ui.painter().clone();
        p.rect_filled(rect, 0.0, th::label());
        p.text(
            pos2(rect.left() + m.ch * 0.5, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::new(m.body, body_family()),
            th::screen(),
        );
        let er = Rect::from_min_max(
            pos2(rect.left() + self.label_w, rect.top() + m.body * 0.15),
            pos2(rect.right() - m.ch, rect.bottom() - m.body * 0.15),
        );
        let e = self.edit.as_mut().expect("editing");
        let mut done = None;
        self.ui
            .scope_builder(egui::UiBuilder::new().max_rect(er), |ui| {
                let te = egui::TextEdit::singleline(&mut e.text)
                    .font(FontId::new(m.body, body_family()))
                    .text_color(th::text())
                    .background_color(th::screen())
                    .frame(egui::Frame::NONE)
                    .desired_width(er.width())
                    .id(id);
                let r = ui.add(te);
                if !e.started {
                    r.request_focus();
                    e.started = true;
                }
                let (enter, esc) = ui.input(|i| {
                    (
                        i.key_pressed(egui::Key::Enter),
                        i.key_pressed(egui::Key::Escape),
                    )
                });
                if esc {
                    done = Some(false);
                } else if enter || (r.lost_focus() && e.started) {
                    done = Some(true);
                }
            });
        self.help = "RETURN keeps the text, ESC cancels".into();
        self.hint = Hint::Edit;
        match done {
            Some(keep) => {
                let e = self.edit.take().expect("editing");
                if keep && e.text != *value {
                    *value = e.text;
                    return true;
                }
                false
            }
            None => false,
        }
    }

    /// The last row was the focused one (for hints set after `row`).
    fn focused_prev(&self) -> bool {
        self.count > 0 && self.count - 1 == self.focus
    }
}

/// Slider bar x range and cell count, right of `<`.
fn slider_geometry(vx: f32, m: Metrics) -> ((f32, f32), usize) {
    let cells = 16;
    let b0 = vx + m.ch * 2.0;
    ((b0, b0 + m.ch * 12.0), cells)
}

/// What the frame hands back to the pages' owner.
pub struct FrameOut {
    /// Back at the top: close the menu.
    pub close: bool,
}

/// Draw the menu: border, screen, title line, tabs, the page's rows (via
/// `page`), help and footer, popup. `status` is the small text at the top right.
pub fn frame(
    menu: &mut Menu,
    ctx: &egui::Context,
    status: &str,
    blocked: bool,
    mut page: impl FnMut(&mut Rows, &mut Menu),
) -> FrameOut {
    let mut out = FrameOut { close: false };
    let screen = ctx.content_rect();
    let m = Metrics::for_screen(screen, ctx.pixels_per_point());
    let mut nav = menu.collect(ctx);
    if blocked {
        // A binding waits for its key: the key is not a menu step.
        nav.clear();
    }

    // Popup first: it takes every step while open.
    if let Some(pop) = &mut menu.popup {
        let n = pop.items.len().max(1);
        for s in std::mem::take(&mut nav) {
            match s {
                Nav::Up => pop.focus = (pop.focus + n - 1) % n,
                Nav::Down => pop.focus = (pop.focus + 1) % n,
                Nav::Accept => {
                    menu.popup_result = Some((pop.tag.clone(), pop.focus));
                    menu.popup = None;
                    menu.scroll = true;
                    break;
                }
                Nav::Back | Nav::More => {
                    menu.popup = None;
                    menu.scroll = true;
                    break;
                }
                _ => {}
            }
        }
    }
    // Tabs and back.
    let mut rest = Vec::new();
    for s in nav {
        match s {
            Nav::PrevTab => {
                menu.tab = menu.tab.step(-1);
                menu.scroll = true;
            }
            Nav::NextTab => {
                menu.tab = menu.tab.step(1);
                menu.scroll = true;
            }
            Nav::Back if menu.stack().len() > 1 => menu.close_sub(),
            Nav::Back => out.close = true,
            n => rest.push(n),
        }
    }
    let peek = menu.peeking();
    let ppp = ctx.pixels_per_point();
    let snap = |x: f32| (x * ppp).round() / ppp;

    // Geometry: a C64-like border around the screen.
    let bx = snap((screen.width() * 0.05).max(m.ch * 2.0));
    let by = snap((screen.height() * 0.06).max(m.row));
    let inner = Rect::from_min_max(screen.min + vec2(bx, by), screen.max - vec2(bx, by));
    let pad = snap(m.ch * 2.0);
    let content_x = (inner.left() + pad, inner.right() - pad);
    let title_y = inner.top() + m.row * 0.9;
    let tabs_y = title_y + m.row * 1.3;
    let rows_top = tabs_y + m.row * 1.1;
    let help_top = inner.bottom() - m.row * 4.6;

    // Background, title, help and footer below the rows' area.
    let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::unique("menu"));
    let painter = ctx.layer_painter(layer);
    if !peek {
        painter.rect_filled(screen, 0.0, th::border());
        painter.rect_filled(inner, 0.0, th::screen());
        let tf = FontId::new(m.title, title_family());
        painter.text(
            pos2(content_x.0, title_y),
            Align2::LEFT_CENTER,
            "**** BADLINE ****",
            tf.clone(),
            th::label(),
        );
        painter.text(
            pos2(content_x.1, title_y),
            Align2::RIGHT_CENTER,
            status,
            FontId::new(m.body, body_family()),
            th::section(),
        );
    }

    let mut help = String::new();
    let mut hint = Hint::None;
    let mut focus_text = (String::new(), String::new());
    let mut clicked_tab = None;
    let mut border_click = false;
    egui::Area::new(egui::Id::unique("menu-area"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .constrain(false)
        .show(ctx, |ui| {
            if peek {
                ui.set_invisible();
            }
            ui.set_min_size(screen.size());
            // Mouse on the border: back / close.
            let br = ui.interact(screen, egui::Id::unique("menu-border"), Sense::click());
            if br.clicked()
                && br
                    .interact_pointer_pos()
                    .is_some_and(|p| !inner.contains(p))
            {
                border_click = true;
            }
            // Tabs (fit the width: smaller font when they would not fit).
            let tab_font = {
                let chars: f32 = Tab::ALL.iter().map(|t| t.label().len() as f32 + 1.6).sum();
                let mut size = m.title;
                let avail = content_x.1 - content_x.0;
                while size > 8.0 / ppp && chars * size > avail {
                    size -= 8.0 / ppp;
                }
                if chars * size > avail {
                    FontId::new(m.body * 0.8, body_family())
                } else {
                    FontId::new(size, title_family())
                }
            };
            let mut x = content_x.0;
            let char_w = tab_font.size;
            for t in Tab::ALL {
                let w = (t.label().len() as f32 + 1.0) * char_w;
                let r = Rect::from_min_size(pos2(x, tabs_y - m.row * 0.45), vec2(w, m.row * 0.9));
                let resp = ui.interact(r, egui::Id::unique(("tab", t.label())), Sense::click());
                let on = t == menu.tab;
                if on {
                    ui.painter().rect_filled(r, 0.0, th::label());
                } else if resp.hovered() {
                    ui.painter().rect_filled(r, 0.0, th::line());
                }
                ui.painter().text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    t.label(),
                    tab_font.clone(),
                    if on { th::screen() } else { th::label() },
                );
                if resp.clicked() {
                    clicked_tab = Some(t);
                }
                x += w + char_w * 0.6;
            }
            ui.painter().line_segment(
                [
                    pos2(content_x.0, rows_top - m.row * 0.35),
                    pos2(content_x.1, rows_top - m.row * 0.35),
                ],
                (snap(m.body / 11.0).max(1.0), th::line()),
            );
            // Back link for the mouse on sub-pages.
            let deep = menu.stack().len() > 1;
            // Rows.
            let area = Rect::from_min_max(
                pos2(content_x.0 - m.ch * 0.5, rows_top),
                pos2(content_x.1 + m.ch * 0.5, help_top - m.row * 0.3),
            );
            let mut rows_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(area)
                    .layout(egui::Layout::top_down(Align::Min)),
            );
            rows_ui.set_clip_rect(area);
            let focus = menu.level().focus;
            let pointer_moved = ctx.input(|i| i.pointer.delta() != Vec2::ZERO);
            let scroll = std::mem::take(&mut menu.scroll);
            let mut edit = menu.edit.take();
            let mouse = menu.popup.is_none();
            egui::ScrollArea::vertical()
                .id_salt(("menu-scroll", menu.tab.label(), menu.stack().len()))
                .auto_shrink(false)
                .show(&mut rows_ui, |ui| {
                    if deep {
                        let r = ui.add(
                            egui::Label::new(
                                egui::RichText::new("← back")
                                    .font(FontId::new(m.body, body_family()))
                                    .color(th::section()),
                            )
                            .sense(Sense::click()),
                        );
                        if r.clicked() {
                            border_click = true;
                        }
                    }
                    let top = ui.cursor().min;
                    let label_w = (ui.available_width() * 0.42).min(m.ch * 28.0);
                    let mut rows = Rows {
                        ui,
                        m,
                        focus,
                        count: 0,
                        nav: rest.clone(),
                        rects: Vec::new(),
                        pointer_moved,
                        mouse,
                        mouse_focus: None,
                        help: String::new(),
                        hint: Hint::None,
                        focus_text: Default::default(),
                        peek: false,
                        edit: &mut edit,
                        label_w,
                        c64: menu.charset.map(|t| {
                            // Whole multiples of 8 pixels, about 1.5 × the body font
                            // (11 px per step) – C64 capitals are 7 of 8 pixels.
                            let ppp = ctx.pixels_per_point();
                            let k = (m.body * ppp / 11.0 * 1.5).round().max(1.0);
                            (t, 8.0 * k / ppp)
                        }),
                    };
                    page(&mut rows, menu);
                    help = std::mem::take(&mut rows.help);
                    hint = rows.hint;
                    focus_text = std::mem::take(&mut rows.focus_text);
                    if rows.peek {
                        menu.peek_until = Some(Instant::now() + Duration::from_millis(1500));
                    }
                    let n = rows.count;
                    let page_rows = ((area.height() / m.row) as usize).max(1);
                    let lvl = menu.level_mut();
                    if let Some(i) = rows.mouse_focus {
                        lvl.focus = i;
                    }
                    let before = lvl.focus;
                    for s in std::mem::take(&mut rows.nav) {
                        let f = &mut lvl.focus;
                        match s {
                            Nav::Up => *f = f.saturating_sub(1),
                            Nav::Down => *f += 1,
                            Nav::PageUp => *f = f.saturating_sub(page_rows),
                            Nav::PageDown => *f += page_rows,
                            Nav::Home => *f = 0,
                            Nav::End => *f = n,
                            _ => {}
                        }
                    }
                    lvl.focus = lvl.focus.min(n.saturating_sub(1));
                    let moved = lvl.focus != before && rows.mouse_focus.is_none();
                    if (moved || scroll)
                        && let Some(r) = rows.rects.get(lvl.focus)
                    {
                        // The first row shows the page from its top (sections
                        // and info rows above it stay visible).
                        let r = if lvl.focus == 0 {
                            r.union(Rect::from_min_size(top, vec2(1.0, 1.0)))
                        } else {
                            *r
                        };
                        rows.ui.scroll_to_rect(r, None);
                    }
                    if moved {
                        ctx.request_repaint();
                    }
                });
            menu.edit = edit;
        });
    if let Some(t) = clicked_tab {
        menu.tab = t;
    }
    if border_click {
        if menu.popup.is_some() {
            menu.popup = None;
        } else if menu.stack().len() > 1 {
            menu.close_sub();
        } else {
            out.close = true;
        }
    }

    if peek {
        // Only a strip with the focused setting: the picture stays visible.
        let font = FontId::new(m.body, body_family());
        let text = format!("{}   < {} >", focus_text.0, focus_text.1);
        let g = painter.layout_no_wrap(text, font, th::screen());
        let r = Rect::from_center_size(
            pos2(screen.center().x, screen.bottom() - m.row * 2.0),
            g.size() + vec2(m.ch * 4.0, m.body),
        );
        painter.rect_filled(r, 0.0, th::label());
        painter.galley(r.center() - g.size() / 2.0, g, th::screen());
        ctx.request_repaint_after(Duration::from_millis(100));
        return out;
    }

    // Help and footer.
    let font = FontId::new(m.body, body_family());
    painter.line_segment(
        [pos2(content_x.0, help_top), pos2(content_x.1, help_top)],
        (snap(m.body / 11.0).max(1.0), th::line()),
    );
    let g = painter.layout(help, font.clone(), th::label(), content_x.1 - content_x.0);
    painter.galley(pos2(content_x.0, help_top + m.body * 0.6), g, th::label());
    painter.text(
        pos2(content_x.0, inner.bottom() - m.row * 0.8),
        Align2::LEFT_CENTER,
        if menu.popup.is_some() {
            footer(menu.device, Hint::Item { more: false }, true)
        } else {
            footer(menu.device, hint, menu.stacks[menu.tab.index()].len() > 1)
        },
        font.clone(),
        th::section(),
    );

    // Popup box.
    if let Some(pop) = &menu.popup {
        let w = pop
            .items
            .iter()
            .map(|s| s.len())
            .chain([pop.title.len()])
            .max()
            .unwrap_or(10) as f32
            * m.ch
            + m.ch * 6.0;
        let w = pop
            .lines
            .iter()
            .map(|s| s.chars().count() as f32 * m.ch + m.ch * 4.0)
            .fold(w, f32::max)
            .min(screen.width() - m.ch * 4.0);
        let top = pop.lines.len() as f32 + if pop.lines.is_empty() { 0.0 } else { 0.5 };
        let h = (pop.items.len() as f32 + top + 2.5) * m.row;
        let r = Rect::from_center_size(screen.center(), vec2(w, h));
        let lp = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::unique("menu-popup"),
        ));
        lp.rect_filled(r.expand(m.ch * 0.5), 0.0, th::label());
        lp.rect_filled(r, 0.0, th::screen());
        lp.text(
            pos2(r.left() + m.ch * 2.0, r.top() + m.row * 0.7),
            Align2::LEFT_CENTER,
            &pop.title,
            FontId::new(m.title, title_family()),
            th::section(),
        );
        for (i, l) in pop.lines.iter().enumerate() {
            lp.text(
                pos2(r.left() + m.ch * 2.0, r.top() + m.row * (1.7 + i as f32)),
                Align2::LEFT_CENTER,
                l,
                font.clone(),
                th::text(),
            );
        }
        let mut chosen = None;
        let mut hover = None;
        for (i, it) in pop.items.iter().enumerate() {
            let rr = Rect::from_min_size(
                pos2(r.left() + m.ch, r.top() + m.row * (1.6 + top + i as f32)),
                vec2(w - m.ch * 2.0, m.row),
            );
            let resp = egui::Area::new(egui::Id::unique(("popup-item", i)))
                .order(egui::Order::Tooltip)
                .fixed_pos(rr.min)
                .show(ctx, |ui| {
                    ui.allocate_rect(Rect::from_min_size(rr.min, rr.size()), Sense::click())
                })
                .inner;
            if resp.hovered() && ctx.input(|i| i.pointer.delta() != Vec2::ZERO) {
                hover = Some(i);
            }
            if resp.clicked() {
                chosen = Some(i);
            }
            let on = i == pop.focus;
            if on {
                lp.rect_filled(rr, 0.0, th::label());
            }
            lp.text(
                pos2(rr.left() + m.ch, rr.center().y),
                Align2::LEFT_CENTER,
                it,
                font.clone(),
                if on { th::screen() } else { th::text() },
            );
        }
        if let Some(i) = hover
            && let Some(p) = &mut menu.popup
        {
            p.focus = i;
        }
        if let Some(i) = chosen
            && let Some(p) = menu.popup.take()
        {
            menu.popup_result = Some((p.tag, i));
            ctx.request_repaint();
        }
    }
    out
}

fn footer(device: Device, hint: Hint, deep: bool) -> String {
    let close = if deep { "back" } else { "close" };
    if device == Device::Mouse {
        let what = match hint {
            Hint::None => "",
            Hint::Change => "click < > to change",
            Hint::Run => "click to run",
            Hint::Open => "click to open",
            Hint::Edit => "click to edit",
            Hint::Item { more: false } => "click to choose",
            Hint::Item { more: true } => "click to choose   right click: more",
        };
        return format!("{what}   click the border: {close}")
            .trim_start()
            .to_string();
    }
    let (ok, back, more, tabs) = match device {
        Device::Pad => ("A", "B", "X", "LB RB tabs"),
        _ => ("RETURN", "ESC", "DEL", "TAB tabs"),
    };
    let what = match hint {
        Hint::None => String::new(),
        Hint::Change => "←→ change".to_string(),
        Hint::Run => format!("{ok} run"),
        Hint::Open => format!("{ok} open"),
        Hint::Edit => format!("{ok} edit"),
        Hint::Item { more: false } => format!("{ok} choose"),
        Hint::Item { more: true } => format!("{ok} choose   {more} more"),
    };
    let mut parts = vec!["↑↓ choose".to_string()];
    if !what.is_empty() {
        parts.push(what);
    }
    parts.push(format!("{back} {close}"));
    parts.push(tabs.to_string());
    parts.join("   ")
}

/// Auto-repeat for held pad directions: the first step at once, then after
/// `DELAY` every `RATE`.
#[derive(Debug, Default)]
pub struct PadRepeat {
    held: Option<(Nav, Instant)>,
    last: Option<Instant>,
}

impl PadRepeat {
    const DELAY: Duration = Duration::from_millis(380);
    const RATE: Duration = Duration::from_millis(90);

    /// `dir`: the direction held now (if any). Returns the step to take.
    pub fn update(&mut self, dir: Option<Nav>, now: Instant) -> Option<Nav> {
        match (dir, self.held) {
            (None, _) => {
                self.held = None;
                None
            }
            (Some(d), Some((h, since))) if d == h => {
                let last = self.last.unwrap_or(since);
                if now.duration_since(since) >= Self::DELAY
                    && now.duration_since(last) >= Self::RATE
                {
                    self.last = Some(now);
                    Some(d)
                } else {
                    None
                }
            }
            (Some(d), _) => {
                self.held = Some((d, now));
                self.last = None;
                Some(d)
            }
        }
    }

    /// Whether a direction is held (the app keeps redrawing for the repeat).
    pub fn active(&self) -> bool {
        self.held.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_repeat_steps_once_then_repeats() {
        let t0 = Instant::now();
        let mut r = PadRepeat::default();
        assert_eq!(r.update(Some(Nav::Down), t0), Some(Nav::Down));
        assert_eq!(
            r.update(Some(Nav::Down), t0 + Duration::from_millis(200)),
            None
        );
        assert_eq!(
            r.update(Some(Nav::Down), t0 + Duration::from_millis(400)),
            Some(Nav::Down)
        );
        assert_eq!(
            r.update(Some(Nav::Down), t0 + Duration::from_millis(450)),
            None
        );
        assert_eq!(
            r.update(Some(Nav::Down), t0 + Duration::from_millis(500)),
            Some(Nav::Down)
        );
        // Another direction steps at once.
        assert_eq!(
            r.update(Some(Nav::Left), t0 + Duration::from_millis(510)),
            Some(Nav::Left)
        );
        assert_eq!(r.update(None, t0 + Duration::from_millis(520)), None);
        assert!(!r.active());
        assert_eq!(
            r.update(Some(Nav::Left), t0 + Duration::from_millis(530)),
            Some(Nav::Left)
        );
    }

    #[test]
    fn tabs_wrap_and_stacks_are_per_tab() {
        let mut m = Menu::new();
        assert_eq!(m.tab.step(-1), Tab::System);
        assert_eq!(Tab::System.step(1), Tab::Media);
        m.go(Tab::Video, Sub::Hotkeys);
        assert_eq!(m.sub(), Sub::Hotkeys);
        m.tab = Tab::Audio;
        assert_eq!(m.sub(), Sub::Top);
        m.tab = Tab::Video;
        assert_eq!(m.sub(), Sub::Hotkeys);
        m.close_sub();
        assert_eq!(m.sub(), Sub::Top);
        m.close_sub();
        assert_eq!(m.sub(), Sub::Top);
    }

    #[test]
    fn popup_choice_is_handed_back_once() {
        let mut m = Menu::new();
        m.popup("file", "x", vec!["a".into(), "b".into()]);
        m.popup_result = Some(("file".into(), 1));
        assert_eq!(m.chosen("other"), None);
        assert_eq!(m.chosen("file"), Some(1));
        assert_eq!(m.chosen("file"), None);
    }

    #[test]
    fn metrics_are_whole_pixel_multiples() {
        for (w, h, ppp) in [
            (875.0, 600.0, 1.0),
            (3440.0, 1440.0, 1.0),
            (1280.0, 800.0, 1.5),
        ] {
            let m = Metrics::for_screen(Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h)), ppp);
            let px = m.body * ppp;
            assert!((px / 11.0).fract().abs() < 1e-4, "{w}x{h}@{ppp}: {px}");
            assert!(((m.title * ppp) / 8.0).fract().abs() < 1e-4);
        }
    }
}
