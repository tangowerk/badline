//! MEDIA and STATES tabs of the menu (M24): drives, datasette, cartridge and the
//! file browser as rows; saved states as a list with previews.

use crate::gui::theme as th;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::menu::{Act, Menu, Rows, Sub};
use super::{DISK_EXT, Entry, Pending, Ui, View, blank_tape_path, has_ext, mmss};
use crate::gui::config::{Config, DriveMode};
use crate::gui::emu::{Cmd, Status};
use badline_core::c64::datasette::Button as TapeKey;

/// What a file browser row asks for.
enum Pick {
    /// RETURN on a file.
    File(PathBuf),
    /// More on a file.
    More(PathBuf),
}

impl Ui {
    pub(super) fn tab_media(&mut self, r: &mut Rows, menu: &mut Menu, cfg: &mut Config, v: &View) {
        match menu.sub() {
            Sub::Drive(dev) => return self.drive_page(r, menu, cfg, v.status, dev),
            Sub::Tape => return self.tape_page(r, menu, cfg, v.status),
            Sub::Cart => return self.cart_page(r, menu, v.status),
            Sub::Medium => return self.medium_page(r, menu, v.status),
            Sub::Pick(dev) => return self.pick_page(r, menu, cfg, v.status, dev),
            _ => {}
        }
        let st = v.status;
        if let Some(i) = menu.chosen("file")
            && let Some(p) = self.pop_path.take()
        {
            match self.file_actions(st, &p).get(i).map(|a| a.1) {
                Some(0) => self.autostart(st, cfg, p),
                Some(8) => self.insert(st, cfg, 8, p),
                Some(9) => self.insert(st, cfg, 9, p),
                Some(1) => self.insert_tape(st, cfg, p),
                _ => {}
            }
        }
        if let Some(m) = &st.medium {
            r.section("PROGRAM");
            if r.go(
                "Running",
                "What badline learned about the program: the joystick port it reads, PAL \
                 or NTSC, real 1541, paddles, light pen – remembered for this program.",
                &m.name,
            ) {
                menu.open(Sub::Medium);
            }
        }
        r.section("DRIVES");
        for dev in [8u8, 9] {
            let d = &st.drives[(dev - 8) as usize];
            let summary = match d.mode {
                DriveMode::Off => "off".to_string(),
                _ => disk_name(d.media.as_deref(), d.has_disk),
            };
            let changed = if d.modified { " (changed)" } else { "" };
            if r.go(
                &format!("Drive {dev}"),
                "Disk, drive type, write protection and the disk's contents.",
                &format!("{summary}{changed}"),
            ) {
                self.list_dev = dev;
                self.emu(Cmd::List(dev));
                menu.open(Sub::Drive(dev));
            }
        }
        let tape = match &st.tape {
            Some(t) => {
                let name = file_name(t.path.as_deref()).unwrap_or_else(|| "tape".into());
                format!("{name}  {:03}", t.counter)
            }
            None => "empty".into(),
        };
        if r.go(
            "Datasette",
            "Insert a tape, press PLAY, record, rewind.",
            &tape,
        ) {
            menu.open(Sub::Tape);
        }
        match &st.cart {
            Some((name, _)) => {
                if r.go("Cartridge", "Save its flash or pull it out.", name) {
                    menu.open(Sub::Cart);
                }
            }
            None => r.info("Cartridge", "none"),
        }
        if let Some((path, names)) = &st.t64
            && names.len() > 1
        {
            r.section("T64 PROGRAMS");
            let mut pick = None;
            for (i, n) in names.iter().enumerate() {
                if r.item(
                    &format!("{:>2}  {n}", i + 1),
                    "",
                    "RETURN starts this program of the T64 archive.",
                    false,
                ) == Act::Accept
                {
                    pick = Some(i);
                }
            }
            if let Some(i) = pick {
                let p = path.clone();
                self.guarded(st, &[8, 9], false, false, Pending::Emu(Cmd::OpenT64(p, i)));
                self.open = self.prompt.is_some();
            }
        }
        if !cfg.recent.is_empty() {
            r.section("RECENT");
            let mut open = None;
            for p in cfg.recent.iter().take(6) {
                // The name without tags and disk markers (#132), like the window title.
                let name = p
                    .file_stem()
                    .map(|s| crate::medium::clean_stem(&s.to_string_lossy()).0)
                    .filter(|n| !n.is_empty())
                    .or_else(|| file_name(Some(p)))
                    .unwrap_or_default();
                let dir = p
                    .parent()
                    .and_then(|d| d.file_name())
                    .map(|d| format!("{}/", d.to_string_lossy()))
                    .unwrap_or_default();
                if r.item(
                    &name,
                    &dir,
                    "RETURN starts it (power cycle and load).",
                    false,
                ) == Act::Accept
                {
                    open = Some(p.clone());
                }
            }
            if let Some(p) = open {
                self.autostart(st, cfg, p);
            }
        }
        r.section("OPEN");
        self.browser.dirs_pickable = false;
        match self.browser_rows(r, menu, true) {
            Some(Pick::File(p)) => self.autostart(st, cfg, p),
            Some(Pick::More(p)) => {
                let items = self.file_actions(st, &p).into_iter().map(|a| a.0).collect();
                let title = file_name(Some(&p)).unwrap_or_default();
                self.pop_path = Some(p);
                menu.popup("file", &title, items);
            }
            None => {}
        }
    }

    /// What can be done with a file: (label, 0 = start, 8/9 = drive, 1 = tape).
    fn file_actions(&self, st: &Status, p: &Path) -> Vec<(String, u8)> {
        let mut v = vec![("Start it".to_string(), 0)];
        if has_ext(p, &DISK_EXT) {
            for dev in [8u8, 9] {
                if st.drives[(dev - 8) as usize].mode != DriveMode::Off {
                    v.push((format!("Into drive {dev} (no reset)"), dev));
                }
            }
        }
        if has_ext(p, &["tap"]) {
            v.push(("Into the datasette".into(), 1));
        }
        v
    }

    /// The browser as rows: the folder line, "..", folders, archives, files.
    /// Letters jump to the first entry that starts with them.
    fn browser_rows(&mut self, r: &mut Rows, menu: &mut Menu, more: bool) -> Option<Pick> {
        let dir = self.browser.title();
        r.note(&dir, th::section());
        if let Some(e) = &self.browser.error {
            r.note(e, th::warn());
        }
        let base = r.next_index();
        // Type-ahead: letters typed within a second add up.
        if !menu.typed.is_empty() {
            let now = Instant::now();
            if self
                .type_ahead
                .1
                .is_none_or(|t| now.duration_since(t) > Duration::from_secs(1))
            {
                self.type_ahead.0.clear();
            }
            self.type_ahead.0.push_str(&menu.typed.to_lowercase());
            self.type_ahead.1 = Some(now);
            let up = self.browser.up().is_some() as usize;
            if let Some(i) = self
                .browser
                .entries
                .iter()
                .position(|(n, _)| n.to_lowercase().starts_with(&self.type_ahead.0))
            {
                menu.set_focus(base + up + i);
            }
        }
        let mut go = None;
        let mut out = None;
        if let Some(parent) = self.browser.up()
            && r.item("..", "", "RETURN: the folder above.", false) == Act::Accept
        {
            go = Some(parent);
        }
        let inside = self.browser.in_archive();
        let mut member = None;
        for (name, kind) in &self.browser.entries {
            let (label, value, help) = match kind {
                Entry::Dir => (
                    format!("{name}/"),
                    String::new(),
                    "RETURN opens the folder.",
                ),
                Entry::Archive => (
                    name.clone(),
                    "archive".to_string(),
                    "RETURN shows what is inside.",
                ),
                Entry::File => (
                    name.clone(),
                    Path::new(name)
                        .extension()
                        .map(|e| e.to_string_lossy().to_ascii_uppercase())
                        .unwrap_or_default(),
                    if more {
                        "RETURN starts it. More: into a drive or the datasette without a reset."
                    } else {
                        "RETURN puts it in."
                    },
                ),
            };
            match r.item(&label, &value, help, more && *kind == Entry::File) {
                Act::Accept => match kind {
                    Entry::Dir | Entry::Archive => go = Some(self.browser.dir.join(name)),
                    Entry::File if inside => member = Some((name.clone(), false)),
                    Entry::File => out = Some(Pick::File(self.browser.dir.join(name))),
                },
                Act::More if *kind == Entry::File => {
                    if inside {
                        member = Some((name.clone(), true));
                    } else {
                        out = Some(Pick::More(self.browser.dir.join(name)));
                    }
                }
                _ => {}
            }
        }
        if self.browser.entries.is_empty() {
            r.note("  (no C64 files here)", th::section());
        }
        if r.action("Home folder", "Jump to your home folder.", "")
            && let Some(h) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        {
            go = Some(PathBuf::from(h));
        }
        if let Some((name, more)) = member
            && let Some(p) = self.browser.extract(&name)
        {
            out = Some(if more { Pick::More(p) } else { Pick::File(p) });
        }
        if let Some(d) = go {
            self.browser.cd(d);
            menu.set_focus(base);
        }
        out
    }

    fn pick_page(&mut self, r: &mut Rows, menu: &mut Menu, cfg: &mut Config, st: &Status, dev: u8) {
        let tape = dev == 1;
        r.section(&if tape {
            "INSERT A TAPE".to_string()
        } else {
            format!("INSERT INTO DRIVE {dev}")
        });
        let virt = !tape && st.drives[(dev - 8) as usize].mode == DriveMode::Virtual;
        self.browser.dirs_pickable = virt;
        if virt
            && !self.browser.at_drives()
            && r.action(
                "Use this folder",
                "The virtual drive reads and writes the files of this folder.",
                "",
            )
        {
            let d = self.browser.dir.clone();
            self.insert(st, cfg, dev, d);
            menu.close_sub();
            return;
        }
        if let Some(Pick::File(p)) = self.browser_rows(r, menu, false) {
            if tape {
                self.insert_tape(st, cfg, p);
            } else {
                self.insert(st, cfg, dev, p);
            }
            menu.close_sub();
        }
    }

    fn drive_page(
        &mut self,
        r: &mut Rows,
        menu: &mut Menu,
        cfg: &mut Config,
        st: &Status,
        dev: u8,
    ) {
        let d = &st.drives[(dev - 8) as usize];
        r.section(&format!("DRIVE {dev}"));
        let modes = [DriveMode::Off, DriveMode::True1541, DriveMode::Virtual];
        let labels = ["Off", "1541-II", "Virtual (host folder)"];
        let cur = modes.iter().position(|&m| m == d.mode).unwrap_or(0);
        if let Some(i) = r.choice(
            "Drive",
            if st.dos_rom {
                "1541-II: the real drive, emulated with its mechanics – everything loads. \
                 Virtual: fast and can use a folder of your computer as the disk."
            } else {
                "No 1541 DOS ROM: only the virtual drive (SYSTEM tab downloads the ROMs)."
            },
            &labels,
            cur,
        ) {
            let mut m = modes[i];
            if m == DriveMode::True1541 && !st.dos_rom {
                m = modes[(i + 1) % 3];
            }
            if m != d.mode {
                cfg.drives.set_mode(dev, m);
                self.config();
                self.guarded(
                    st,
                    &[dev],
                    false,
                    false,
                    Pending::Emu(Cmd::SetDrive(dev, m)),
                );
            }
        }
        if d.mode == DriveMode::Off {
            return;
        }
        if r.go(
            "Disk",
            "Choose a disk image (or, on the virtual drive, a folder).",
            &if d.live.is_some() {
                "real disk".to_string()
            } else {
                disk_name(d.media.as_deref(), d.has_disk)
            },
        ) {
            self.browser.refresh();
            menu.open(Sub::Pick(dev));
        }
        if d.mode == DriveMode::True1541 {
            let label = match &d.live {
                Some(l) if l.inserted => "in use".to_string(),
                Some(l) if !l.present => "no disk in it".to_string(),
                Some(l) if l.total > 0 => format!("reading {}/{}", l.read, l.total),
                Some(_) => "starting …".to_string(),
                None => String::new(),
            };
            if r.action(
                "Real disk (Greaseweazle)",
                "Uses the disk in a drive on a Greaseweazle USB adapter as this drive's \
                 disk. In real time the real head follows the emulated one and what the \
                 C64 writes is on the real disk a moment later; read first, the whole \
                 disk is read before it goes in. Changing the disk in the real drive \
                 changes it here too.",
                &label,
            ) {
                self.guarded(
                    st,
                    &[dev],
                    false,
                    false,
                    Pending::Emu(Cmd::InsertLive(
                        dev,
                        cfg.drives.gw_pitch(),
                        cfg.drives.gw_access == super::super::config::GwAccess::Realtime,
                    )),
                );
            }
            if dev == 8 {
                let all = super::super::config::Speeder::ALL;
                let labels: Vec<&str> = all.iter().map(|s| s.label()).collect();
                if let Some(k) = r.choice(
                    "Parallel speeder",
                    "A parallel cable from the user port to this drive with a speeder's \
                     KERNAL and drive ROM: DolphinDOS 2 (with the 8 KB drive RAM \
                     expansion) or SpeedDOS Plus – loads many times faster, also from a \
                     real disk. \"cable only\" keeps the stock ROMs for parallel copiers \
                     (Burst Nibbler, 15 Second Copy). Changing it restarts the C64; the \
                     ROMs are downloaded the first time.",
                    &labels,
                    all.iter()
                        .position(|&s| s == cfg.drives.speeder)
                        .unwrap_or(0),
                ) && all[k] != cfg.drives.speeder
                {
                    cfg.drives.speeder = all[k];
                    self.config();
                    self.actions.push(super::super::ui::Action::Speeder);
                }
            }
            let tpis = [0u16, 48, 96];
            if let Some(k) = r.choice(
                "Greaseweazle drive",
                "The PC drive on the Greaseweazle: a 360 KB drive steps one cylinder per \
                 track (no half tracks), a 1.2 MB drive two. Writing an image needs it – \
                 the wrong one scrambles the disk. Reading finds it from the disk.",
                &["not set", "360 KB (48 TPI)", "1.2 MB (96 TPI)"],
                tpis.iter()
                    .position(|&t| t == cfg.drives.gw_tpi)
                    .unwrap_or(0),
            ) {
                cfg.drives.gw_tpi = tpis[k];
                self.config();
            }
            {
                use super::super::config::GwAccess;
                let modes = [GwAccess::Realtime, GwAccess::Cache];
                if let Some(k) = r.choice(
                    "Real disk access",
                    "Real time: the real head follows the emulated one, every read comes \
                     from the disk as it turns, writes reach it a moment later – like a \
                     real 1541, so no warp. Read first: the whole disk is read before it \
                     goes in and served from memory; writes go back in the background. \
                     Applies to the next real disk put in.",
                    &["real time", "read first"],
                    modes
                        .iter()
                        .position(|&m| m == cfg.drives.gw_access)
                        .unwrap_or(0),
                ) {
                    cfg.drives.gw_access = modes[k];
                    self.config();
                    self.emu(Cmd::GwRealtime(modes[k] == GwAccess::Realtime));
                }
            }
            let tag = format!("gw-write-{dev}");
            if menu.chosen(&tag) == Some(1)
                && let Some(tpi96) = cfg.drives.gw_tpi96()
            {
                self.emu(Cmd::WriteReal(dev, tpi96));
            }
            let busy = st.gw_write.as_ref().is_some_and(|p| !p.finished);
            let can_write =
                d.has_disk && d.live.is_none() && cfg.drives.gw_tpi96().is_some() && !busy;
            if r.action_on(
                "Write onto the real disk",
                "Writes this drive's disk onto the disk in the Greaseweazle drive (it is \
                 overwritten) and reads every track back. Needs the Greaseweazle drive type.",
                if cfg.drives.gw_tpi96().is_none() {
                    "set the drive type"
                } else {
                    ""
                },
                can_write,
            ) {
                let name = disk_name(d.media.as_deref(), d.has_disk);
                menu.dialog(
                    &tag,
                    "Write onto the real disk?",
                    vec![
                        format!("{name} replaces everything on the disk in the"),
                        "Greaseweazle drive. Every track is read back.".into(),
                    ],
                    vec!["Cancel".into(), "Write".into()],
                );
            }
            if let Some(p) = &st.gw_write {
                let text = if let Some(e) = &p.error {
                    format!("{}: {e}", p.name)
                } else if !p.finished {
                    format!("{}: track position {}/{}", p.name, p.done, p.total)
                } else if p.failed.is_empty() {
                    format!("{}: written, every track verified", p.name)
                } else {
                    format!("{}: {} tracks did not read back", p.name, p.failed.len())
                };
                if p.error.is_some() || !p.failed.is_empty() {
                    r.info_color("Writing", &text, th::warn());
                } else {
                    r.info("Writing", &text);
                }
            }
            if let Some(l) = &d.live {
                let mut info = if l.inserted && l.live {
                    let real = l
                        .real_head
                        .map_or("–".into(), crate::gw::write::track_label);
                    format!(
                        "real time, head T{} (real T{real})",
                        crate::gw::write::track_label(d.half_track as usize)
                    )
                } else if l.inserted {
                    format!("in the drive, {} positions", l.total)
                } else if !l.present {
                    "taken out – put a disk into the real drive".to_string()
                } else {
                    format!("reading {}/{} positions", l.read, l.total)
                };
                if l.writes_pending > 0 {
                    info += &format!(", writing {}", l.writes_pending);
                }
                if l.writes_done > 0 {
                    info += &format!(", {} written", l.writes_done);
                }
                r.info("Real disk", &info);
                if l.live && l.inserted {
                    let ms = |v: Option<f64>| v.map_or("–".into(), |v| format!("{v:.1} ms"));
                    r.info(
                        "Stream",
                        &format!(
                            "ahead {}, rotation off {}, gaps {}",
                            ms(l.lead_ms),
                            ms(l.lock_ms.map(f64::abs)),
                            l.gaps
                        ),
                    );
                    if l.writes_done > 0 || l.writes_pending > 0 {
                        let ok = l.write_errors.is_empty();
                        r.info(
                            "Verify",
                            &if ok {
                                format!("{} track(s) written and read back", l.writes_done)
                            } else {
                                format!("{} problem(s), see below", l.write_errors.len())
                            },
                        );
                    }
                }
                if let Some(e) = l.error.as_ref().or(l.write_errors.last()) {
                    r.info_color("Problem", e, th::warn());
                }
            }
        }
        if let Some((pos, n)) = d.set
            && r.action(
                "Next disk of the set",
                "Puts the next disk or side of this program into the drive (after the last \
                 one: the first again).",
                &format!("now {} of {n}", pos + 1),
            )
        {
            self.guarded(st, &[dev], false, false, Pending::Emu(Cmd::NextDisk));
        }
        if r.action_on(
            "Eject",
            "Takes the disk out (asks first about unsaved changes).",
            "",
            d.has_disk,
        ) {
            self.guarded(st, &[dev], false, false, Pending::Emu(Cmd::Eject(dev)));
        }
        let saveable = d.has_disk && d.media.as_ref().is_some_and(|p| p.is_file());
        if r.action_on(
            "Save changes",
            "Writes what the C64 changed back into the image file (a D64 that is no \
             longer clean becomes a G64 next to it).",
            if d.modified { "changed" } else { "" },
            saveable && d.modified,
        ) {
            self.emu(Cmd::Save(dev));
        }
        let can_protect = d.has_disk && d.media.as_ref().is_none_or(|p| p.is_file());
        if let Some(on) = r.toggle_on(
            "Write protect",
            "Like the notch of a real disk: the drive refuses to write.",
            d.write_protect,
            can_protect,
        ) {
            self.emu(Cmd::WriteProtect(dev, on));
        }
        if d.mode == DriveMode::Virtual {
            if let Some(on) = r.toggle(
                "Fast KERNAL load",
                "Loads and saves through the KERNAL at once instead of over the serial \
                 bus. Fast loaders still use the bus.",
                d.traps,
            ) {
                cfg.drives.traps = on;
                self.config();
                self.emu(Cmd::Traps(on));
            }
            if let Some((desc, status)) = &d.vdrive {
                r.info("Status", status);
                r.info("Storage", desc);
            }
        } else {
            r.info(
                "Head",
                &format!(
                    "track {:.1}   motor {}",
                    d.track(),
                    if d.motor {
                        format!("on, {:.1} rpm", d.rpm)
                    } else {
                        "off".into()
                    }
                ),
            );
        }
        r.section("CONTENTS");
        let mut load = None;
        match &d.listing {
            None => r.note("  (reading …)", th::section()),
            Some(l) if l.note.is_some() => r.note(
                &format!("  {}", l.note.clone().unwrap_or_default()),
                th::section(),
            ),
            Some(l) if r.has_charset() => {
                // As LIST shows it, in the C64's own character set.
                if let Some(h) = &l.header {
                    r.c64_line(&crate::gui::emu::header_line(h), &l.title, "", false);
                } else {
                    r.info_color("Disk name", &l.title, th::text());
                }
                for e in &l.entries {
                    if r.c64_line(
                        &crate::gui::emu::list_line(e),
                        &format!("\"{}\"", e.name),
                        &format!("RETURN: LOAD\"{}\",{dev},1 and RUN.", e.name),
                        true,
                    ) == Act::Accept
                    {
                        load = Some(e.raw.clone());
                    }
                }
                if let Some(f) = l.free {
                    r.c64_line(&crate::gui::emu::free_line(f), "", "", false);
                }
            }
            Some(l) => {
                r.info_color("Disk name", &l.title, th::text());
                for e in &l.entries {
                    if r.item(
                        &format!("\"{}\"", e.name),
                        &format!("{:>4}  {}", e.blocks, e.kind),
                        &format!("RETURN: LOAD\"{}\",{dev},1 and RUN.", e.name),
                        false,
                    ) == Act::Accept
                    {
                        load = Some(e.raw.clone());
                    }
                }
                if let Some(f) = l.free {
                    r.info("Blocks free", &f.to_string());
                }
            }
        }
        if r.action("Read again", "Reads the directory again.", "") {
            self.emu(Cmd::List(dev));
        }
        if let Some(name) = load {
            self.emu(Cmd::LoadFile(dev, name));
            self.open = false;
        }
    }

    fn tape_page(&mut self, r: &mut Rows, menu: &mut Menu, cfg: &mut Config, st: &Status) {
        r.section("DATASETTE");
        let name = st
            .tape
            .as_ref()
            .map(|t| file_name(t.path.as_deref()).unwrap_or_else(|| "tape".into()))
            .unwrap_or_else(|| "empty".into());
        if r.go("Tape", "Choose a TAP file.", &name) {
            self.browser.refresh();
            menu.open(Sub::Pick(1));
        }
        if r.action(
            "New blank tape",
            "Inserts an empty tape to record on (new-tape.tap next to your files).",
            "",
        ) {
            self.emu(Cmd::BlankTape(blank_tape_path(cfg)));
        }
        let Some(t) = &st.tape else {
            return;
        };
        r.info(
            "Counter",
            &format!(
                "{:03}   {} / {}{}",
                t.counter,
                mmss(t.seconds),
                mmss(t.length),
                if t.motor { "   motor on" } else { "" }
            ),
        );
        let play = self.chord(cfg, crate::gui::hotkeys::Hot::TapePlay);
        let stop = self.chord(cfg, crate::gui::hotkeys::Hot::TapeStop);
        for (key, label, help) in [
            (TapeKey::Play, "PLAY", format!("Hotkey {play}")),
            (TapeKey::Stop, "STOP", format!("Hotkey {stop}")),
            (TapeKey::Rewind, "REWIND", String::new()),
            (TapeKey::FastForward, "FAST FORWARD", String::new()),
            (
                TapeKey::Record,
                "RECORD",
                "Hold RECORD and PLAY like on the real datasette: the program's SAVE records."
                    .to_string(),
            ),
        ] {
            let on = t.button == key && key != TapeKey::Stop;
            if r.action(label, &help, if on { "pressed" } else { "" }) {
                self.emu(Cmd::TapeKey(key));
            }
        }
        if r.action(
            "Back to the start",
            "Rewinds the tape to the counter 000 at once.",
            "",
        ) {
            self.emu(Cmd::TapeRewindStart);
        }
        if r.action_on(
            "Save the recording",
            "Writes what was recorded into the TAP file.",
            if t.modified { "recorded" } else { "" },
            t.modified && t.path.is_some(),
        ) {
            self.emu(Cmd::SaveTape);
        }
        if r.action("Eject", "Takes the tape out.", "") {
            self.emu(Cmd::EjectTape);
        }
    }

    /// The running program's card (#132): name, fingerprint, remembered settings.
    fn medium_page(&mut self, r: &mut Rows, menu: &mut Menu, st: &Status) {
        let Some(m) = &st.medium else {
            menu.close_sub();
            return;
        };
        r.section("PROGRAM");
        r.info("Name", &m.name);
        r.info("Fingerprint", &m.fingerprint);
        r.section("REMEMBERED");
        if m.lines.is_empty() {
            r.info("Nothing yet", "");
        }
        for l in &m.lines {
            r.info(l, "");
        }
        if r.action_on(
            "Forget",
            "Forgets the joystick port, machine and answers badline remembered for this \
             program (it detects them again).",
            "",
            !m.lines.is_empty(),
        ) {
            self.emu(Cmd::ForgetMedium);
        }
    }

    fn cart_page(&mut self, r: &mut Rows, menu: &mut Menu, st: &Status) {
        let Some((name, kind)) = &st.cart else {
            menu.close_sub();
            return;
        };
        r.section("CARTRIDGE");
        r.info("Name", name);
        r.info("Type", kind);
        if st.cart_freeze
            && r.action(
                "Freeze",
                "Presses the freeze button: the cartridge stops the program and shows its menu.",
                "",
            )
        {
            self.emu(Cmd::Freeze);
            menu.close_sub();
            self.open = false;
        }
        if r.action_on(
            "Save the flash",
            "Writes what the program flashed back into the CRT file.",
            if st.cart_modified { "changed" } else { "" },
            st.cart_modified && st.cart_path.is_some(),
        ) {
            self.emu(Cmd::SaveCart);
        }
        if r.action(
            "Pull it out",
            "Removes the cartridge and power cycles the C64.",
            "",
        ) {
            self.guarded(st, &[], true, false, Pending::Emu(Cmd::EjectCart));
            menu.close_sub();
        }
    }

    pub(super) fn tab_states(&mut self, r: &mut Rows, menu: &mut Menu, cfg: &mut Config, v: &View) {
        let st = v.status;
        self.states.sync(st.states_gen);
        if let Sub::Note(id) = menu.sub() {
            let mut text = self
                .states
                .entries
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.meta.note.clone())
                .unwrap_or_default();
            r.section("NOTE");
            if r.text(
                "Note",
                "A few words to find this state again.",
                &mut text,
                "(none)",
            ) {
                self.states.set_note(&id, &text);
                menu.close_sub();
            }
            return;
        }
        if let Some(i) = menu.chosen("state")
            && let Some(id) = self.pop_state.clone()
        {
            match i {
                0 => self.load_state(st, id),
                1 => menu.open(Sub::Note(id)),
                2 => {
                    let dir = self.export_dir();
                    self.states.export(&id, &dir);
                }
                _ => menu.popup(
                    "delete",
                    "Delete this state?",
                    vec!["Keep it".into(), "Delete".into()],
                ),
            }
        }
        if menu.chosen("delete") == Some(1)
            && let Some(id) = self.pop_state.take()
        {
            self.states.delete(&id);
        }
        let save = self.chord(cfg, crate::gui::hotkeys::Hot::SaveState);
        let load = self.chord(cfg, crate::gui::hotkeys::Hot::LoadState(1));
        r.section("SAVE AND LOAD");
        if r.action(
            "Save the machine now",
            &format!(
                "Saves the running C64 with its disks, cartridge and tape as a new entry. \
                 Hotkey {save}; {load} loads the newest."
            ),
            "",
        ) {
            self.emu(Cmd::SaveState);
        }
        if r.action(
            "Save as a cartridge",
            "Writes memory, chips and CPU as a startable EasyFlash cartridge (.crt) into \
             the screenshot folder – it runs on other emulators, an EasyFlash or an \
             Ultimate too. Drives and tape are not part of it.",
            "",
        ) {
            self.emu(Cmd::SnapCart(cfg.video.screenshot_dir()));
        }
        if r.action(
            "Save as a program",
            "Writes the same snapshot as a program (.prg) into the screenshot folder: \
             LOAD and RUN it on any C64 and it continues here. Needs a little memory \
             the program does not use; drives, tape and cartridges are not part of it.",
            "",
        ) {
            self.emu(Cmd::SnapPrg(cfg.video.screenshot_dir()));
        }
        if let Some(on) = r.toggle(
            "Continue where I left off",
            "Saves the machine when badline quits and resumes it at the next start.",
            cfg.machine.resume,
        ) {
            cfg.machine.resume = on;
            self.emu(Cmd::Resume(on));
            self.config();
        }
        let programs = self.states.programs();
        if programs.len() > 1 {
            let mut opts = vec!["All programs"];
            opts.extend(programs.iter().map(String::as_str));
            let cur = programs
                .iter()
                .position(|p| *p == self.states.filter)
                .map_or(0, |i| i + 1);
            if let Some(i) = r.choice("Show", "Only the states of one program.", &opts, cur) {
                self.states.filter = if i == 0 {
                    String::new()
                } else {
                    programs[i - 1].clone()
                };
            }
        }
        let shown = self.states.shown();
        r.section(&format!(
            "SAVED  {}  {}",
            self.states.entries.len(),
            crate::gui::states::size_text(self.states.total_size())
        ));
        if let Some(m) = &self.states.message {
            r.note(&format!("  {m}"), th::section());
        }
        if shown.is_empty() {
            r.note(
                &format!("  No saved states yet – {save} saves the running machine."),
                th::section(),
            );
        }
        let th = r.m.row * 2.6;
        let size = egui::vec2(th * 384.0 / 272.0, th);
        let ctx = r.ui.ctx().clone();
        for e in &shown {
            let tex = self.states.thumb(&ctx, &e.id).map(|t| (t.id(), size));
            let mut info = format!(
                "{} · played {}{}",
                crate::gui::states::date_text(e.meta.saved_ms),
                crate::gui::states::play_time(e.meta.play_seconds()),
                if e.meta.ntsc() { " · NTSC" } else { "" }
            );
            if !e.meta.note.is_empty() {
                info.push('\n');
                info.push_str(&e.meta.note);
            }
            match r.item_thumb(
                &e.meta.program,
                &info,
                "RETURN loads this state. More: note, export, delete.",
                true,
                tex,
            ) {
                Act::Accept => self.load_state(st, e.id.clone()),
                Act::More => {
                    self.pop_state = Some(e.id.clone());
                    menu.popup(
                        "state",
                        &e.meta.program,
                        vec![
                            "Load it".into(),
                            "Write a note".into(),
                            format!("Export to {}", crate::gui::show_path(&self.export_dir())),
                            "Delete".into(),
                        ],
                    );
                }
                _ => {}
            }
        }
    }

    fn load_state(&mut self, st: &Status, id: String) {
        self.request_load_state(st, crate::gui::states::Which::Id(id));
        if self.prompt.is_none() {
            self.open = false;
        }
    }

    /// Export goes to the folder the MEDIA tab's browser shows.
    fn export_dir(&self) -> PathBuf {
        let b = &self.browser.dir;
        if b.is_dir() {
            b.clone()
        } else {
            b.parent().map(Path::to_path_buf).unwrap_or_default()
        }
    }

    fn insert_tape(&mut self, st: &Status, cfg: &mut Config, p: PathBuf) {
        cfg.add_recent(&p);
        self.config();
        self.guarded(st, &[], false, true, Pending::Emu(Cmd::InsertTape(p)));
    }
}

fn file_name(p: Option<&Path>) -> Option<String> {
    p.and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
}

fn disk_name(media: Option<&Path>, has_disk: bool) -> String {
    file_name(media).unwrap_or_else(|| if has_disk { "(disk)" } else { "empty" }.into())
}
