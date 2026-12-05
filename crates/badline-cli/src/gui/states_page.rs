//! Data behind the menu's STATES tab (M14 S2, list form since M24): the saved
//! states newest first, a program filter, preview textures, notes, delete and
//! export. Drawing lives in `ui/media.rs`.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use super::states::{Entry, Store};

pub struct StatesPage {
    store: Store,
    pub entries: Vec<Entry>,
    /// `Status::states_gen` the list was read at (`None` = read on next show).
    seen_gen: Option<u64>,
    thumbs: HashMap<String, egui::TextureHandle>,
    /// Program filter ("" = all).
    pub filter: String,
    /// Last result (deleted, exported, error).
    pub message: Option<String>,
}

impl StatesPage {
    pub fn new(store: Store) -> StatesPage {
        StatesPage {
            store,
            entries: Vec::new(),
            seen_gen: None,
            thumbs: HashMap::new(),
            filter: String::new(),
            message: None,
        }
    }

    /// Re-read the list next time the page shows (page opened).
    pub fn invalidate(&mut self) {
        self.seen_gen = None;
    }

    /// Re-read the list when the emulation saved or loaded since.
    pub fn sync(&mut self, states_gen: u64) {
        if self.seen_gen != Some(states_gen) {
            self.seen_gen = Some(states_gen);
            self.refresh();
        }
    }

    fn refresh(&mut self) {
        self.entries = self.store.list();
        let ids: BTreeSet<&String> = self.entries.iter().map(|e| &e.id).collect();
        self.thumbs.retain(|id, _| ids.contains(id));
        if !self.filter.is_empty() && !self.entries.iter().any(|e| e.meta.program == self.filter) {
            self.filter.clear();
        }
    }

    pub fn thumb(&mut self, ctx: &egui::Context, id: &str) -> Option<egui::TextureHandle> {
        if let Some(t) = self.thumbs.get(id) {
            return Some(t.clone());
        }
        let (w, h, rgb) = self.store.preview_rgb(id)?;
        let img = egui::ColorImage::from_rgb([w, h], &rgb);
        let t = ctx.load_texture(format!("state-{id}"), img, egui::TextureOptions::LINEAR);
        self.thumbs.insert(id.to_string(), t.clone());
        Some(t)
    }

    /// Program names of all states (filter choices), sorted.
    pub fn programs(&self) -> Vec<String> {
        let set: BTreeSet<&String> = self.entries.iter().map(|e| &e.meta.program).collect();
        set.into_iter().cloned().collect()
    }

    /// The entries the filter shows.
    pub fn shown(&self) -> Vec<Entry> {
        self.entries
            .iter()
            .filter(|e| self.filter.is_empty() || e.meta.program == self.filter)
            .cloned()
            .collect()
    }

    pub fn total_size(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }

    pub fn delete(&mut self, id: &str) {
        self.message = Some(match self.store.delete(id) {
            Ok(()) => "deleted".into(),
            Err(e) => e,
        });
        self.refresh();
    }

    pub fn export(&mut self, id: &str, dir: &Path) {
        let Some(e) = self.entries.iter().find(|e| e.id == id) else {
            return;
        };
        self.message = Some(match self.store.export(e, dir) {
            Ok(p) => format!("exported to {}", p.display()),
            Err(e) => e,
        });
    }

    pub fn set_note(&mut self, id: &str, text: &str) {
        let text = text.trim().to_string();
        match self.store.set_note(id, &text) {
            Ok(()) => {
                if let Some(x) = self.entries.iter_mut().find(|x| x.id == id) {
                    x.meta.note = text;
                }
            }
            Err(err) => self.message = Some(err),
        }
    }
}
