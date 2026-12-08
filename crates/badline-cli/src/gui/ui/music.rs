//! MUSIC tab (#43, M48 S2): the jukebox. Now playing with sub-tunes and time, shuffle
//! and repeat, the HVSC library (download, folder, composers, search) and a playlist
//! that is kept in the data folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::menu::{Act, Menu, Rows, Sub};
use super::{Action, Pending, Ui, View};
use crate::gui::config::Config;
use crate::gui::emu::{Cmd, Status};
use crate::gui::jukebox::{Item, Jukebox, Repeat};
use crate::gui::theme as th;
use crate::hvsc::{self, Chip, Library, Playlist, Tune};
use badline_core::c64::sid::{Mixer, SidModel};

/// Most search results shown.
const RESULTS: usize = 200;

/// The library as the background threads leave it.
#[derive(Clone, Debug, Default)]
pub enum LibState {
    /// Not looked for yet.
    #[default]
    Idle,
    Scanning,
    Ready(Arc<Library>),
    /// Downloading or unpacking: message and progress.
    Busy(String, Option<f64>),
    /// No tune folder there (the download is offered).
    Missing(PathBuf),
    Failed(String),
}

/// MUSIC state kept across frames.
#[derive(Default)]
pub struct Music {
    lib: Arc<Mutex<LibState>>,
    cancel: Arc<AtomicBool>,
    pub jukebox: Jukebox,
    search: String,
    results: Vec<usize>,
    searched: String,
    folder: String,
    playlist: Option<Playlist>,
    /// Settings taken over from the config once.
    configured: bool,
    /// A jukebox hotkey pressed (next/previous tune), handled next frame.
    pub hot: Option<crate::gui::hotkeys::Hot>,
    /// Voice mixer (#40): voices 1-3 and digis muted / soloed (this session only).
    mute: [bool; 4],
    solo: [bool; 4],
    /// The mixer must be sent to the emulation (start, config applied, changes).
    pub mixer_changed: bool,
}

/// What the emulation gets from the mixer rows and the config.
fn mixer_of(mute: [bool; 4], solo: [bool; 4], cfg: &Config) -> Mixer {
    let bits = |b: [bool; 4]| (0..4).filter(|&i| b[i]).fold(0u8, |m, i| m | 1 << i);
    let on = if solo.iter().any(|&s| s) {
        bits(solo)
    } else {
        !bits(mute) & 0xF
    };
    Mixer {
        on,
        pan: cfg
            .audio
            .stereo
            .then(|| cfg.audio.pan.map(|p| p as f32 / 100.0)),
    }
}

fn playlist_path() -> PathBuf {
    crate::util::data_dir().join("music/playlist.txt")
}

fn mmss(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The chip a tune file asks for, read from its header.
fn file_chip(path: &Path) -> Option<SidModel> {
    let mut head = [0u8; 0x7C];
    let mut f = std::fs::File::open(path).ok()?;
    let n = std::io::Read::read(&mut f, &mut head).ok()?;
    match hvsc::parse_header("", &head[..n])?.chip {
        Chip::Mos6581 => Some(SidModel::Mos6581),
        Chip::Mos8580 => Some(SidModel::Mos8580),
        _ => None,
    }
}

impl Music {
    pub fn state(&self) -> LibState {
        self.lib.lock().unwrap().clone()
    }

    /// A scan or download runs.
    pub fn working(&self) -> bool {
        matches!(
            &*self.lib.lock().unwrap(),
            LibState::Scanning | LibState::Busy(..)
        )
    }

    fn library(&self) -> Option<Arc<Library>> {
        match &*self.lib.lock().unwrap() {
            LibState::Ready(l) => Some(l.clone()),
            _ => None,
        }
    }

    /// Index the tune folder in the background (again).
    pub fn rescan(&mut self, cfg: &Config) {
        let dir = cfg.music.dir.clone().unwrap_or_else(hvsc::download_dir);
        let lib = self.lib.clone();
        *lib.lock().unwrap() = LibState::Scanning;
        self.results.clear();
        self.searched.clear();
        std::thread::spawn(move || {
            let st = match hvsc::find_root(&dir) {
                None => LibState::Missing(dir),
                Some(root) => match Library::scan(&root) {
                    Ok(l) if l.tunes.is_empty() => LibState::Missing(dir),
                    Ok(l) => LibState::Ready(Arc::new(l)),
                    Err(e) => LibState::Failed(e),
                },
            };
            *lib.lock().unwrap() = st;
        });
    }

    /// Download the complete HVSC into the data folder, then index it.
    fn download(&mut self) {
        let lib = self.lib.clone();
        let cancel = self.cancel.clone();
        cancel.store(false, Ordering::Relaxed);
        *lib.lock().unwrap() = LibState::Busy("starting".into(), None);
        std::thread::spawn(move || {
            let dest = hvsc::download_dir();
            let r = hvsc::download(&dest, &mut |msg, frac| {
                *lib.lock().unwrap() = LibState::Busy(msg.to_string(), frac);
                !cancel.load(Ordering::Relaxed)
            });
            let st = match r.and_then(|(_, root)| Library::scan(&root)) {
                Ok(l) => LibState::Ready(Arc::new(l)),
                Err(e) => LibState::Failed(format!("download: {e}")),
            };
            *lib.lock().unwrap() = st;
        });
    }

    fn playlist(&mut self) -> &mut Playlist {
        self.playlist
            .get_or_insert_with(|| Playlist::load(&playlist_path()))
    }

    fn save_playlist(&mut self) {
        let p = self.playlist().clone();
        if let Err(e) = p.save(&playlist_path()) {
            eprintln!("playlist: {e}");
        }
    }

    /// A queue entry for a library tune.
    fn item(lib: &Library, t: &Tune, song: u16) -> Item {
        Item {
            path: lib.file(t),
            song,
            title: if t.name.is_empty() {
                t.file_title()
            } else {
                t.name.clone()
            },
            lengths: t.lengths.clone(),
        }
    }

    /// A queue entry for a playlist line (library path or file).
    fn entry_item(&self, e: &hvsc::Entry) -> Item {
        if let Some(lib) = self.library()
            && let Some(i) = lib.find(&e.path)
        {
            return Music::item(&lib, &lib.tunes[i], e.song);
        }
        let path = PathBuf::from(&e.path);
        Item {
            title: path
                .file_stem()
                .map(|s| s.to_string_lossy().replace('_', " "))
                .unwrap_or_default(),
            path,
            song: e.song,
            lengths: Vec::new(),
        }
    }

    /// The playlist line for a file: its library path when it is in the library.
    fn entry_for(&self, path: &Path, song: u16) -> hvsc::Entry {
        let lib_path = self.library().and_then(|l| {
            let rel = path.strip_prefix(&l.root).ok()?;
            let rel: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let p = format!("/{}", rel.join("/"));
            l.find(&p).map(|_| p)
        });
        hvsc::Entry {
            path: lib_path.unwrap_or_else(|| path.to_string_lossy().into_owned()),
            song,
        }
    }
}

impl Ui {
    /// Every frame: the jukebox asks for the next song when one has run out.
    pub(super) fn music_tick(&mut self, cfg: &Config, v: &View) {
        if !self.music.configured {
            self.music.configured = true;
            let j = &mut self.music.jukebox;
            j.shuffle = cfg.music.shuffle;
            j.repeat = Repeat::from_label(&cfg.music.repeat);
            j.default_ms = cfg.music.default_secs * 1000;
            j.seed(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.as_nanos() as u64),
            );
        }
        if std::mem::take(&mut self.music.mixer_changed) {
            let m = mixer_of(self.music.mute, self.music.solo, cfg);
            self.actions.push(Action::Emu(Cmd::Mixer(m)));
        }
        use crate::gui::hotkeys::Hot;
        let hot = self.music.hot.take();
        let asked = match hot {
            Some(Hot::NextTune) => self.music.jukebox.next_entry(),
            Some(Hot::PrevTune) => self.music.jukebox.prev(),
            _ => self.music.jukebox.tick(v.status.tune.as_ref()),
        };
        if hot.is_some() && asked.is_none() {
            self.shared_notice("jukebox: nothing queued (MUSIC tab)".into());
        }
        if let Some(p) = asked {
            self.play(v.status, cfg, p.0, p.1);
        }
    }

    /// Mini player (Alt+J): title, composer, song and time in a corner of the
    /// picture while a tune plays.
    pub(super) fn mini_player(&self, ctx: &egui::Context, v: &View) {
        let Some(t) = v.status.tune.as_ref() else {
            return;
        };
        let title = if t.name.is_empty() {
            t.path
                .file_stem()
                .map(|s| s.to_string_lossy().replace('_', " "))
                .unwrap_or_default()
        } else {
            t.name.clone()
        };
        let time = match (t.elapsed_ms, self.music.jukebox.length(t)) {
            (None, _) => "starting".to_string(),
            (Some(e), Some(l)) if self.music.jukebox.active() => {
                format!("{} / {}", mmss(e), mmss(l as u64))
            }
            (Some(e), _) => mmss(e),
        };
        let screen = ctx.content_rect();
        let pic = v.picture.intersect(screen);
        // Top right: the OSD notices use the top left.
        egui::Area::new(egui::Id::unique("mini-player"))
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(egui::pos2(pic.max.x - 12.0, pic.min.y + 12.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(th::status_bg())
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        let f = |s: String, size: f32| super::px(s, size).color(th::status_text());
                        ui.label(f(format!("♪ {title}"), 14.0));
                        if !t.author.is_empty() {
                            ui.label(f(t.author.clone(), 12.0));
                        }
                        ui.label(f(format!("song {} / {}   {time}", t.song, t.songs), 12.0));
                    });
            });
    }

    fn play(&mut self, st: &Status, cfg: &Config, path: PathBuf, song: u16) {
        let chip = if cfg.music.tune_chip {
            file_chip(&path)
        } else {
            None
        };
        // A plugged cartridge is removed for the tune: ask about its changes first.
        let cmd = Cmd::PlayTune { path, song, chip };
        self.guarded(st, &[], st.cart.is_some(), false, Pending::Emu(cmd));
    }

    /// Play `items` from entry `start` (the queue is replaced).
    fn play_items(&mut self, st: &Status, cfg: &Config, items: Vec<Item>, start: usize) {
        if let Some(p) = self.music.jukebox.play_queue(items, start) {
            self.play(st, cfg, p.0, p.1);
        }
    }

    pub(super) fn tab_music(&mut self, r: &mut Rows, menu: &mut Menu, cfg: &mut Config, v: &View) {
        if matches!(self.music.state(), LibState::Idle) {
            self.music.rescan(cfg);
        }
        match menu.sub() {
            Sub::Composers(None) => return self.letters_page(r, menu),
            Sub::Composers(Some(c)) => return self.letter_page(r, menu, c),
            Sub::Group(g) => return self.group_page(r, v.status, cfg, &g),
            Sub::Playlist => return self.playlist_page(r, menu, v.status, cfg),
            _ => {}
        }
        self.now_playing(r, v.status, cfg);
        self.playback(r, cfg);
        self.mixer_rows(r, cfg);
        self.library_rows(r, menu, v.status, cfg);
    }

    fn now_playing(&mut self, r: &mut Rows, st: &Status, cfg: &mut Config) {
        let tune = st.tune.as_ref();
        r.section("NOW PLAYING");
        let Some(t) = tune else {
            r.note(
                "Nothing plays. Pick a tune below, search, or open a .sid file.",
                th::label(),
            );
            return;
        };
        let title = if t.name.is_empty() {
            t.path
                .file_stem()
                .map(|s| s.to_string_lossy().replace('_', " "))
                .unwrap_or_default()
        } else {
            t.name.clone()
        };
        r.info("Title", &title);
        r.info("Composer", &t.author);
        if !t.released.is_empty() {
            r.info("Released", &t.released);
        }
        let songs: Vec<String> = (1..=t.songs)
            .map(|s| format!("{s} / {}", t.songs))
            .collect();
        let refs: Vec<&str> = songs.iter().map(String::as_str).collect();
        if let Some(i) = r.choice(
            "Song",
            "Sub-tune of this file (games often have their sound effects and jingles \
             as extra songs).",
            &refs,
            t.song.saturating_sub(1) as usize,
        ) && let Some(p) = self.music.jukebox.song(t, i as u16 + 1)
        {
            self.play(st, cfg, p.0, p.1);
        }
        let len = self.music.jukebox.length(t);
        let time = match (t.elapsed_ms, len) {
            (None, _) => "starting".to_string(),
            (Some(e), Some(l)) if self.music.jukebox.active() => {
                format!("{} / {}", mmss(e), mmss(l as u64))
            }
            (Some(e), _) => mmss(e),
        };
        r.info("Time", &time);
        r.info(
            "Chip",
            match t.chip {
                SidModel::Mos6581 => "6581",
                SidModel::Mos8580 => "8580",
            },
        );
        let queued = !self.music.jukebox.queue.is_empty();
        if r.action_on("Next", "Next tune of the list.", "", queued)
            && let Some(p) = self.music.jukebox.next_entry()
        {
            self.play(st, cfg, p.0, p.1);
        }
        if r.action_on("Previous", "Previous tune of the list.", "", queued)
            && let Some(p) = self.music.jukebox.prev()
        {
            self.play(st, cfg, p.0, p.1);
        }
        if r.action(
            "Add to playlist",
            "Keep this song in the playlist (MUSIC → Playlist).",
            "",
        ) {
            let e = self.music.entry_for(&t.path, t.song);
            self.music.playlist().entries.push(e);
            self.music.save_playlist();
            self.shared_notice(format!("added to the playlist: {title}"));
        }
    }

    fn playback(&mut self, r: &mut Rows, cfg: &mut Config) {
        r.section("PLAYBACK");
        if let Some(on) = r.toggle(
            "Shuffle",
            "Play the list in random order.",
            self.music.jukebox.shuffle,
        ) {
            self.music.jukebox.set_shuffle(on);
            cfg.music.shuffle = on;
            self.actions.push(Action::Config);
        }
        let labels: Vec<&str> = Repeat::ALL.iter().map(|r| r.label()).collect();
        let cur = Repeat::ALL
            .iter()
            .position(|&x| x == self.music.jukebox.repeat)
            .unwrap_or(0);
        if let Some(i) = r.choice(
            "Repeat",
            "off: stop at the end of the list; list: start it over; song: play the \
             song again.",
            &labels,
            cur,
        ) {
            self.music.jukebox.repeat = Repeat::ALL[i];
            cfg.music.repeat = Repeat::ALL[i].label().into();
            self.actions.push(Action::Config);
        }
        if let Some(on) = r.toggle(
            "Visuals",
            "While a tune plays, the voices draw over the picture: a ribbon of each \
             voice's pitch (thickness = volume), sparks on every note, the background \
             follows the filter (Alt+Shift+J).",
            cfg.music.visuals,
        ) {
            cfg.music.visuals = on;
            self.actions.push(Action::Config);
        }
        if let Some(on) = r.toggle(
            "Mini player",
            "A small box with title, composer and time over the picture while a tune \
             plays (Alt+J). Next / previous tune: Alt+PageDown / Alt+PageUp.",
            cfg.music.mini,
        ) {
            cfg.music.mini = on;
            self.actions.push(Action::Config);
        }
        if let Some(on) = r.toggle(
            "Tune's own chip",
            "Play each tune on the SID it was written for (6581 or 8580, from the file) \
             instead of the chip chosen under MACHINE.",
            cfg.music.tune_chip,
        ) {
            cfg.music.tune_chip = on;
            self.actions.push(Action::Config);
        }
        const SECS: [u32; 6] = [60, 120, 180, 300, 600, 0];
        let names = [
            "1 min",
            "2 min",
            "3 min",
            "5 min",
            "10 min",
            "until skipped",
        ];
        let cur = SECS
            .iter()
            .position(|&s| s == cfg.music.default_secs)
            .unwrap_or(2);
        if let Some(i) = r.choice(
            "Unknown length",
            "How long songs play that the song length database does not know.",
            &names,
            cur,
        ) {
            cfg.music.default_secs = SECS[i];
            self.music.jukebox.default_ms = SECS[i] * 1000;
            self.actions.push(Action::Config);
        }
    }

    fn mixer_rows(&mut self, r: &mut Rows, cfg: &mut Config) {
        r.section("MIXER");
        const STATES: [&str; 3] = ["on", "mute", "solo"];
        let names = ["Voice 1", "Voice 2", "Voice 3", "Digis"];
        for (i, name) in names.iter().enumerate() {
            let cur = if self.music.solo[i] {
                2
            } else {
                self.music.mute[i] as usize
            };
            let help = if i == 3 {
                "Samples played through the volume register ($D418). Muted, the volume \
                 stays at 15 – volume fades are gone too. Mute and solo last until badline \
                 quits."
            } else {
                "mute: this voice is silent; solo: only the soloed parts play. Works for \
                 games too. Mute and solo last until badline quits."
            };
            if let Some(k) = r.choice(name, help, &STATES, cur) {
                self.music.mute[i] = k == 1;
                self.music.solo[i] = k == 2;
                self.music.mixer_changed = true;
            }
        }
        if let Some(on) = r.toggle(
            "Stereo",
            "Each voice at its own place left or right (the C64 is mono: badline splits \
             the voices; a filtered voice can only be placed with the others that go \
             through the filter). Mono while \"keep pitch\" is on.",
            cfg.audio.stereo,
        ) {
            cfg.audio.stereo = on;
            self.actions.push(Action::Config);
        }
        if cfg.audio.stereo {
            for (i, pan) in cfg.audio.pan.iter_mut().enumerate() {
                let p = *pan;
                let text = match p {
                    0 => "centre".to_string(),
                    p if p < 0 => format!("{}% left", -p),
                    p => format!("{p}% right"),
                };
                if let Some(v) = r.slider(
                    &format!("Voice {} place", i + 1),
                    "Where the voice sits between left and right.",
                    p as f32,
                    (-100.0, 100.0, 10.0),
                    &text,
                ) {
                    *pan = v as i8;
                    self.actions.push(Action::Config);
                }
            }
        }
        if let Some(on) = r.toggle(
            "Spectrum",
            "Frequency bars of the sound over the picture (bottom left).",
            cfg.audio.spectrum,
        ) {
            cfg.audio.spectrum = on;
            self.actions.push(Action::Config);
        }
        if let Some(on) = r.toggle(
            "Oscilloscope",
            "The three voices and the sum over the picture (bottom right, Alt+O).",
            cfg.audio.scope,
        ) {
            cfg.audio.scope = on;
            self.actions.push(Action::Config);
        }
    }

    fn library_rows(&mut self, r: &mut Rows, menu: &mut Menu, st: &Status, cfg: &mut Config) {
        r.section("LIBRARY");
        let state = self.music.state();
        match &state {
            LibState::Idle | LibState::Scanning => {
                r.note("Looking at the tune folder …", th::label())
            }
            LibState::Busy(msg, frac) => {
                let pct = frac
                    .map(|f| format!(" ({:.0} %)", f * 100.0))
                    .unwrap_or_default();
                r.note(&format!("{msg}{pct}"), th::text());
                if r.action("Cancel", "Stop the download.", "") {
                    self.music.cancel.store(true, Ordering::Relaxed);
                }
            }
            LibState::Missing(dir) => {
                r.note(
                    &format!(
                        "No tunes in {}. Download the High Voltage SID Collection \
                         (about 60,000 tunes, 85 MB, unpacked 470 MB) or choose a folder.",
                        crate::gui::show_path(dir)
                    ),
                    th::text(),
                );
            }
            LibState::Failed(e) => r.note(e, th::warn()),
            LibState::Ready(lib) => {
                let known = lib.tunes.iter().filter(|t| !t.lengths.is_empty()).count();
                r.info(
                    "Tunes",
                    &format!("{} ({} with song length)", lib.tunes.len(), known),
                );
            }
        }
        let busy = matches!(state, LibState::Busy(..) | LibState::Scanning);
        let have = matches!(state, LibState::Ready(_));
        if !have
            && r.action_on(
                "Download HVSC",
                "Download the complete High Voltage SID Collection from hvsc.c64.org into \
                 badline's data folder and unpack it there. The tunes are copyrighted – \
                 for private listening (HVSC's disclaimer).",
                "85 MB",
                !busy,
            )
        {
            cfg.music.dir = None;
            self.actions.push(Action::Config);
            self.music.download();
        }
        if self.music.folder.is_empty() {
            self.music.folder = cfg
                .music
                .dir
                .as_ref()
                .map(|d| d.display().to_string())
                .unwrap_or_default();
        }
        let mut folder = self.music.folder.clone();
        if r.text(
            "Folder",
            "A folder with .sid files – an unpacked HVSC (the folder holding C64Music, or \
             C64Music itself) or your own collection. Empty = the downloaded HVSC.",
            &mut folder,
            "downloaded HVSC",
        ) {
            self.music.folder = folder.clone();
            cfg.music.dir = (!folder.trim().is_empty()).then(|| PathBuf::from(folder.trim()));
            self.actions.push(Action::Config);
            self.music.rescan(cfg);
        }
        let n = self.music.playlist().entries.len();
        if r.go(
            "Playlist",
            "Your playlist: play it, remove songs.",
            &n.to_string(),
        ) {
            menu.open(Sub::Playlist);
        }
        let Some(lib) = self.music.library() else {
            return;
        };
        if r.go(
            "Composers",
            "All composers (HVSC MUSICIANS) and the other folders, by letter.",
            "",
        ) {
            menu.open(Sub::Composers(None));
        }
        if r.action(
            "Shuffle everything",
            "Play the whole library in random order.",
            "",
        ) {
            let items: Vec<Item> = lib.tunes.iter().map(|t| Music::item(&lib, t, 0)).collect();
            self.music.jukebox.set_shuffle(true);
            cfg.music.shuffle = true;
            self.actions.push(Action::Config);
            let start = (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_micros()) as usize)
                % items.len().max(1);
            self.play_items(st, cfg, items, start);
        }
        let mut q = self.music.search.clone();
        if r.text(
            "Search",
            "Words from title, composer, release or path – every word must match.",
            &mut q,
            "title, composer, year …",
        ) {
            self.music.search = q;
        }
        if self.music.search != self.music.searched {
            self.music.searched = self.music.search.clone();
            self.music.results = lib.search(&self.music.search, RESULTS);
        }
        if !self.music.searched.trim().is_empty() {
            r.section(&format!(
                "RESULTS ({}{})",
                self.music.results.len(),
                if self.music.results.len() >= RESULTS {
                    "+"
                } else {
                    ""
                }
            ));
            let results = self.music.results.clone();
            self.tune_rows(r, st, cfg, &lib, &results);
        }
    }

    /// One row per tune; RETURN plays from it (the rows are the queue), More adds
    /// it to the playlist.
    fn tune_rows(
        &mut self,
        r: &mut Rows,
        st: &Status,
        cfg: &mut Config,
        lib: &Arc<Library>,
        idx: &[usize],
    ) {
        for (k, &i) in idx.iter().enumerate() {
            let t = &lib.tunes[i];
            let label = if t.name.is_empty() {
                t.file_title()
            } else {
                t.name.clone()
            };
            let mut value = t.author.clone();
            if let Some(l) = t.length(t.start_song) {
                value += &format!("  {}", mmss(l as u64));
            }
            if t.songs > 1 {
                value += &format!("  ({} songs)", t.songs);
            }
            if t.sids > 1 {
                value += &format!("  {}SID: first chip only", t.sids);
            }
            let help = format!(
                "{} · {} · RETURN plays from here, X / right click adds to the playlist.",
                t.path, t.released
            );
            match r.item(&label, &value, &help, true) {
                Act::Accept => {
                    let items = idx
                        .iter()
                        .map(|&j| Music::item(lib, &lib.tunes[j], 0))
                        .collect();
                    self.play_items(st, cfg, items, k);
                }
                Act::More => {
                    let e = hvsc::Entry {
                        path: t.path.clone(),
                        song: 0,
                    };
                    self.music.playlist().entries.push(e);
                    self.music.save_playlist();
                    self.shared_notice(format!("added to the playlist: {label}"));
                }
                _ => {}
            }
        }
    }

    fn letters_page(&mut self, r: &mut Rows, menu: &mut Menu) {
        let Some(lib) = self.music.library() else {
            r.note("The library is not ready.", th::label());
            return;
        };
        r.section("COMPOSERS");
        let groups = lib.groups();
        let mut letters: Vec<(char, usize)> = Vec::new();
        for (g, _) in groups {
            let c = initial(g);
            match letters.last_mut() {
                Some((l, n)) if *l == c => *n += 1,
                _ => letters.push((c, 1)),
            }
        }
        letters.sort_by_key(|l| l.0);
        letters.dedup_by(|a, b| {
            if a.0 == b.0 {
                b.1 += a.1;
                true
            } else {
                false
            }
        });
        for (c, n) in letters {
            if r.go(&c.to_string(), "", &n.to_string()) {
                menu.open(Sub::Composers(Some(c)));
            }
        }
    }

    fn letter_page(&mut self, r: &mut Rows, menu: &mut Menu, c: char) {
        let Some(lib) = self.music.library() else {
            return;
        };
        r.section(&format!("COMPOSERS – {c}"));
        for (g, tunes) in lib.groups() {
            let g = g.clone();
            if initial(&g) != c {
                continue;
            }
            let name = if g.is_empty() {
                "(top folder)".to_string()
            } else {
                g.replace('_', " ")
            };
            if r.go(&name, "", &tunes.len().to_string()) {
                menu.open(Sub::Group(g.clone()));
            }
        }
    }

    fn group_page(&mut self, r: &mut Rows, st: &Status, cfg: &mut Config, g: &str) {
        let Some(lib) = self.music.library() else {
            return;
        };
        let tunes: Vec<usize> = lib
            .groups()
            .iter()
            .find(|(n, _)| n == g)
            .map(|(_, t)| t.clone())
            .unwrap_or_default();
        r.section(&g.replace('_', " ").to_uppercase());
        if r.action(
            "Play all",
            "Play every tune of this folder.",
            &tunes.len().to_string(),
        ) {
            let items = tunes
                .iter()
                .map(|&j| Music::item(&lib, &lib.tunes[j], 0))
                .collect();
            self.play_items(st, cfg, items, 0);
        }
        self.tune_rows(r, st, cfg, &lib, &tunes);
    }

    fn playlist_page(&mut self, r: &mut Rows, menu: &mut Menu, st: &Status, cfg: &mut Config) {
        let entries = self.music.playlist().entries.clone();
        r.section(&format!("PLAYLIST ({})", entries.len()));
        if let Some(i) = menu.chosen("music-entry")
            && let Some(k) = self.music_pick.take()
        {
            let pl = self.music.playlist();
            match i {
                0 if k > 0 => pl.entries.swap(k, k - 1),
                1 if k + 1 < pl.entries.len() => pl.entries.swap(k, k + 1),
                2 if k < pl.entries.len() => {
                    pl.entries.remove(k);
                }
                _ => {}
            }
            self.music.save_playlist();
        }
        if entries.is_empty() {
            r.note(
                "Empty. Add songs with X / right click in the library or \"Add to playlist\" \
                 while one plays.",
                th::label(),
            );
            return;
        }
        if r.action("Play", "Play the playlist from the start.", "") {
            let items = entries.iter().map(|e| self.music.entry_item(e)).collect();
            self.play_items(st, cfg, items, 0);
        }
        if r.action("Clear", "Remove every song from the playlist.", "") {
            self.music.playlist().entries.clear();
            self.music.save_playlist();
        }
        r.section("SONGS");
        for (k, e) in entries.iter().enumerate() {
            let it = self.music.entry_item(e);
            let song = if e.song > 0 {
                format!("song {}", e.song)
            } else {
                String::new()
            };
            match r.item(
                &it.title,
                &song,
                &format!(
                    "{} · RETURN plays from here, X / right click: move or remove.",
                    e.path
                ),
                true,
            ) {
                Act::Accept => {
                    let items = entries.iter().map(|e| self.music.entry_item(e)).collect();
                    self.play_items(st, cfg, items, k);
                }
                Act::More => {
                    self.music_pick = Some(k);
                    menu.popup(
                        "music-entry",
                        &it.title,
                        vec!["Move up".into(), "Move down".into(), "Remove".into()],
                    );
                }
                _ => {}
            }
        }
    }
}

/// Letter a group is listed under ('#' for digits and others).
fn initial(g: &str) -> char {
    match g.chars().next().map(|c| c.to_ascii_uppercase()) {
        Some(c) if c.is_ascii_alphabetic() => c,
        _ => '#',
    }
}
