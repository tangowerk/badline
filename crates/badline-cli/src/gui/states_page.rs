//! "States" page of the overlay (M14 S2): the saved states as a preview grid,
//! newest first, with a program filter, notes, multi-select delete and export.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use egui::{Color32, RichText, Stroke, Vec2};

use super::states::{self, Entry, Store};
use super::ui::{ACCENT, MUTED, heading, px};

/// Preview size in the grid (half the visible 384×272 crop).
const THUMB: Vec2 = Vec2::new(192.0, 136.0);

/// What the page asks the overlay to do.
pub enum PageAction {
    Load(String),
}

pub struct StatesPage {
    store: Store,
    entries: Vec<Entry>,
    /// `Status::states_gen` the list was read at (`None` = read on next show).
    seen_gen: Option<u64>,
    thumbs: HashMap<String, egui::TextureHandle>,
    selected: BTreeSet<String>,
    /// Program filter ("" = all).
    filter: String,
    /// Note being edited: (entry id, text).
    note: Option<(String, String)>,
    /// The note field takes the keyboard focus on its first frame.
    note_focus: bool,
    confirm_delete: bool,
    message: Option<String>,
}

impl StatesPage {
    pub fn new(store: Store) -> StatesPage {
        StatesPage {
            store,
            entries: Vec::new(),
            seen_gen: None,
            thumbs: HashMap::new(),
            selected: BTreeSet::new(),
            filter: String::new(),
            note: None,
            note_focus: false,
            confirm_delete: false,
            message: None,
        }
    }

    /// Re-read the list next time the page shows (page opened).
    pub fn invalidate(&mut self) {
        self.seen_gen = None;
    }

    fn refresh(&mut self) {
        self.entries = self.store.list();
        let ids: BTreeSet<&String> = self.entries.iter().map(|e| &e.id).collect();
        self.selected.retain(|id| ids.contains(id));
        self.thumbs.retain(|id, _| ids.contains(id));
        if self.note.as_ref().is_some_and(|(id, _)| !ids.contains(id)) {
            self.note = None;
        }
    }

    fn thumb(&mut self, ctx: &egui::Context, id: &str) -> Option<egui::TextureHandle> {
        if let Some(t) = self.thumbs.get(id) {
            return Some(t.clone());
        }
        let (w, h, rgb) = self.store.preview_rgb(id)?;
        let img = egui::ColorImage::from_rgb([w, h], &rgb);
        let t = ctx.load_texture(format!("state-{id}"), img, egui::TextureOptions::LINEAR);
        self.thumbs.insert(id.to_string(), t.clone());
        Some(t)
    }

    /// Draw the page. `export_dir` is where Export copies the state files.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        states_gen: u64,
        export_dir: &Path,
    ) -> Vec<PageAction> {
        if self.seen_gen != Some(states_gen) {
            self.seen_gen = Some(states_gen);
            self.refresh();
        }
        let mut out = Vec::new();
        let total: u64 = self.entries.iter().map(|e| e.size).sum();
        heading(
            ui,
            "States",
            &format!(
                "{} saved · {} · click a picture to load · Alt+S saves",
                self.entries.len(),
                states::size_text(total)
            ),
        );
        if self.entries.is_empty() {
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "No saved states yet. Alt+S saves the running machine – with its disks, \
                     cartridge and tape – as a new entry; Alt+L loads the newest, Alt+1..9 the \
                     newest to ninth newest.",
                )
                .color(MUTED),
            );
            return out;
        }
        self.toolbar(ui, export_dir);
        if let Some(m) = &self.message {
            ui.label(RichText::new(m).color(MUTED).small());
        }
        ui.add_space(6.0);
        let shown: Vec<Entry> = self
            .entries
            .iter()
            .filter(|e| self.filter.is_empty() || e.meta.program == self.filter)
            .cloned()
            .collect();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(10.0, 10.0);
            for e in &shown {
                if let Some(a) = self.card(ui, e) {
                    out.push(a);
                }
            }
        });
        out
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, export_dir: &Path) {
        let programs: BTreeSet<String> = self
            .entries
            .iter()
            .map(|e| e.meta.program.clone())
            .collect();
        let before = self.filter.clone();
        ui.horizontal(|ui| {
            let label = if self.filter.is_empty() {
                "all programs".to_string()
            } else {
                self.filter.clone()
            };
            egui::ComboBox::from_id_salt("states-filter")
                .selected_text(label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.filter, String::new(), "all programs");
                    for p in &programs {
                        ui.selectable_value(&mut self.filter, p.clone(), p);
                    }
                });
            if self.filter != before {
                // Ticked entries the filter hides must not be deleted unseen.
                self.selected.clear();
                self.confirm_delete = false;
                self.message = None;
            }
            let n = self.selected.len();
            if n == 0 {
                ui.label(
                    RichText::new("tick pictures to delete or export")
                        .color(MUTED)
                        .small(),
                );
                return;
            }
            if ui.small_button("none").clicked() {
                self.selected.clear();
                self.confirm_delete = false;
            }
            if self.confirm_delete {
                let b = egui::Button::new(
                    RichText::new(format!("really delete {n}?")).color(Color32::WHITE),
                )
                .fill(Color32::from_rgb(0xA0, 0x30, 0x30));
                if ui.add(b).clicked() {
                    let mut errs = Vec::new();
                    for id in std::mem::take(&mut self.selected) {
                        if let Err(e) = self.store.delete(&id) {
                            errs.push(e);
                        }
                    }
                    self.message = Some(if errs.is_empty() {
                        format!("{n} deleted")
                    } else {
                        errs.join("; ")
                    });
                    self.confirm_delete = false;
                    self.refresh();
                }
                if ui.small_button("keep").clicked() {
                    self.confirm_delete = false;
                }
            } else if ui.button(format!("Delete {n}")).clicked() {
                self.confirm_delete = true;
            }
            if ui
                .button(format!("Export {n}"))
                .on_hover_text(format!("copies the .bls files to {}", export_dir.display()))
                .clicked()
            {
                let mut done = 0;
                let mut errs = Vec::new();
                for e in self
                    .entries
                    .iter()
                    .filter(|e| self.selected.contains(&e.id))
                {
                    match self.store.export(e, export_dir) {
                        Ok(_) => done += 1,
                        Err(err) => errs.push(err),
                    }
                }
                self.message = Some(if errs.is_empty() {
                    format!("{done} exported to {}", export_dir.display())
                } else {
                    errs.join("; ")
                });
            }
            ui.label(
                RichText::new(format!("→ {} (Media page folder)", export_dir.display()))
                    .color(MUTED)
                    .small(),
            );
        });
    }

    fn card(&mut self, ui: &mut egui::Ui, e: &Entry) -> Option<PageAction> {
        let mut action = None;
        let selected = self.selected.contains(&e.id);
        let tex = self.thumb(ui.ctx(), &e.id);
        egui::Frame::new()
            .fill(Color32::from_black_alpha(70))
            .stroke(Stroke::new(
                1.0,
                if selected {
                    ACCENT
                } else {
                    Color32::from_white_alpha(18)
                },
            ))
            .corner_radius(8)
            .inner_margin(6)
            .show(ui, |ui| {
                ui.set_width(THUMB.x);
                ui.vertical(|ui| {
                    let resp = match &tex {
                        Some(t) => ui.add(
                            egui::Image::new((t.id(), THUMB))
                                .corner_radius(4)
                                .sense(egui::Sense::click()),
                        ),
                        None => {
                            let (r, resp) = ui.allocate_exact_size(THUMB, egui::Sense::click());
                            ui.painter()
                                .rect_filled(r, 4.0, Color32::from_black_alpha(120));
                            resp
                        }
                    };
                    if resp
                        .on_hover_text("click: load this state")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        action = Some(PageAction::Load(e.id.clone()));
                    }
                    ui.horizontal(|ui| {
                        let mut on = selected;
                        if ui.checkbox(&mut on, "").changed() {
                            self.confirm_delete = false;
                            if on {
                                self.selected.insert(e.id.clone());
                            } else {
                                self.selected.remove(&e.id);
                            }
                        }
                        ui.label(px(&e.meta.program, 14.0).color(Color32::WHITE));
                    });
                    ui.label(
                        RichText::new(format!(
                            "{} · played {}{}",
                            states::date_text(e.meta.saved_ms),
                            states::play_time(e.meta.play_seconds()),
                            if e.meta.ntsc() { " · NTSC" } else { "" }
                        ))
                        .color(MUTED)
                        .small(),
                    );
                    self.note_row(ui, e);
                });
            });
        action
    }

    fn note_row(&mut self, ui: &mut egui::Ui, e: &Entry) {
        let editing = self.note.as_ref().is_some_and(|(id, _)| *id == e.id);
        if editing {
            let mut commit = false;
            let mut cancel = false;
            if let Some((_, text)) = &mut self.note {
                let r = ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text("note")
                        .desired_width(THUMB.x),
                );
                if std::mem::take(&mut self.note_focus) {
                    r.request_focus();
                }
                commit = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
                ui.horizontal(|ui| {
                    commit |= ui.small_button("save note").clicked();
                    cancel |= ui.small_button("cancel").clicked();
                });
            }
            if commit && let Some((id, text)) = self.note.take() {
                let text = text.trim().to_string();
                match self.store.set_note(&id, &text) {
                    Ok(()) => {
                        if let Some(x) = self.entries.iter_mut().find(|x| x.id == id) {
                            x.meta.note = text;
                        }
                    }
                    Err(err) => self.message = Some(err),
                }
            } else if cancel {
                self.note = None;
            }
            return;
        }
        let (text, color) = if e.meta.note.is_empty() {
            ("+ note".to_string(), MUTED)
        } else {
            (e.meta.note.clone(), Color32::from_rgb(0xDD, 0xDD, 0xEE))
        };
        let r = ui.add(
            egui::Label::new(RichText::new(text).color(color).small())
                .wrap()
                .sense(egui::Sense::click()),
        );
        if r.on_hover_text("click: edit the note").clicked() {
            self.note = Some((e.id.clone(), e.meta.note.clone()));
            self.note_focus = true;
        }
    }
}
