//! Settings tabs of the menu (M24): MACHINE, VIDEO, AUDIO, INPUT, SYSTEM.
//! One row per setting; explanations live in the help line of the focused row.

use crate::gui::theme as th;
use badline_core::c64::sid::{Board, SidModel};
use badline_core::c64::vic::VicModel;
use std::path::PathBuf;

use super::menu::{Act, Menu, Rows, Sub};
use super::{Action, Pending, Ui, UpdateView, View, volume};
use crate::gui::config::{Config, KeyboardMode};
use crate::gui::emu::Cmd;
use crate::gui::hotkeys::Hot;

/// Rewind buffer choices (seconds; 0 = off).
const REWIND: [(u32, &str); 6] = [
    (0, "Off"),
    (10, "10 s"),
    (30, "30 s"),
    (60, "1 min"),
    (120, "2 min"),
    (300, "5 min"),
];

impl Ui {
    pub(super) fn tab_machine(
        &mut self,
        r: &mut Rows,
        menu: &mut Menu,
        cfg: &mut Config,
        v: &View,
    ) {
        match menu.sub() {
            Sub::PhoneBook => return self.phone_book(r, menu, cfg, v),
            Sub::Phone(i) => return self.phone_entry(r, menu, cfg, v, i),
            _ => {}
        }
        let running = v.status.model;
        r.section("MACHINE");
        if r.action(
            "Reset",
            "Like the reset button: the program restarts, disks stay in the drives.",
            "",
        ) {
            self.emu(Cmd::Reset);
            self.open = false;
        }
        if r.action(
            "Power cycle",
            "Switch the C64 off and on again (needed after a model change). Disks stay \
             in the drives.",
            "",
        ) {
            self.emu(Cmd::HardReset);
            self.open = false;
        }
        if let Some(on) = r.toggle(
            "Warp",
            "Runs as fast as the computer can, sound muted.",
            v.warp,
        ) {
            self.emu(Cmd::Warp(on));
        }
        if let Some(on) = r.toggle(
            "Pause",
            "Stops the C64 until you switch it on again.",
            v.paused,
        ) {
            self.emu(Cmd::Pause(on));
        }
        let models: Vec<&str> = VicModel::ALL.iter().map(|m| m.preset_label()).collect();
        let vic = cfg.machine.vic_model();
        let cur = VicModel::ALL.iter().position(|&m| m == vic).unwrap_or(0);
        let note = match vic {
            VicModel::Mos6569 => "The original C64 (breadbin), PAL, 50 Hz.",
            VicModel::Mos8565 => "C64C, PAL: shows the grey dots of colour writes.",
            VicModel::Mos6567R8 => "USA/Japan C64, NTSC, 1.0227 MHz, 60 Hz.",
            VicModel::Mos6567R56A => "Early NTSC breadbin with 64 cycles per line.",
            VicModel::Mos8562 => "NTSC C64C with grey dots.",
            VicModel::Mos8565Early => "The first C64C chips, PAL, without grey dots.",
        };
        let help = if running == vic {
            format!("{note} Takes effect at the next power cycle.")
        } else {
            format!(
                "{note} Running now: {} – power cycle to switch.",
                running.preset_label()
            )
        };
        if let Some(i) = r.choice("Model", &help, &models, cur) {
            let m = VicModel::ALL[i];
            cfg.machine.vic = m.name().into();
            self.emu(Cmd::Vic(m));
            self.config();
        }
        let sid = cfg.machine.sid_model();
        if let Some(i) = r.choice(
            "Sound chip (SID)",
            "6581: the original C64's SID. 8580: C64C / C64 II. Waveforms, filter and \
             output stage are measured on real chips. Takes effect at the next power cycle.",
            &["6581 – original C64", "8580 – C64C"],
            (sid == SidModel::Mos8580) as usize,
        ) {
            let m = [SidModel::Mos6581, SidModel::Mos8580][i];
            cfg.machine.sid = m.name().into();
            self.emu(Cmd::Sid(m));
            self.config();
        }

        r.section("LOADING AND TIME");
        if let Some(on) = r.toggle(
            "Fast loading",
            "Warps while a disk or tape loads and the picture hardly changes. Back to \
             normal speed when the load ends, the picture comes alive, BASIC waits for \
             input or you press a key or the joystick.",
            cfg.machine.auto_warp,
        ) {
            cfg.machine.auto_warp = on;
            self.emu(Cmd::AutoWarp(on));
            self.config();
        }
        if let Some(on) = r.toggle(
            "Automatic disk change",
            "For programs on several disks or sides (files named like \"game (disk 2)\" or \
             \"game_side_b\" next to each other, or an .m3u list): when the screen asks for \
             another disk of the set, it goes into drive 8 by itself.",
            cfg.machine.auto_disk_swap,
        ) {
            cfg.machine.auto_disk_swap = on;
            self.emu(Cmd::AutoDiskSwap(on));
            self.config();
        }
        let auto = if cfg.machine.run_ahead_auto {
            format!("Auto ({})", v.status.run_ahead)
        } else {
            "Auto".to_string()
        };
        let opts = [
            "Off",
            auto.as_str(),
            "1 frame",
            "2 frames",
            "3 frames",
            "4 frames",
        ];
        let cur = if cfg.machine.run_ahead_auto {
            1
        } else {
            match cfg.machine.run_ahead.min(4) {
                0 => 0,
                n => n as usize + 1,
            }
        };
        if let Some(i) = r.choice(
            "Run-ahead",
            "Shows the picture frames ahead so games that react late feel immediate. \
             Auto measures how late the running program reacts at its first inputs and \
             remembers it per program. Off in warp and while loading.",
            &opts,
            cur,
        ) {
            cfg.machine.run_ahead_auto = i == 1;
            if i != 1 {
                cfg.machine.run_ahead = i.saturating_sub(1) as u32;
            }
            self.emu(Cmd::RunAhead(cfg.machine.run_ahead_mode()));
            self.config();
        }
        let secs = cfg.machine.rewind_seconds();
        let cur = REWIND
            .iter()
            .enumerate()
            .min_by_key(|(_, (s, _))| s.abs_diff(secs))
            .map_or(0, |(i, _)| i);
        let labels: Vec<&str> = REWIND.iter().map(|w| w.1).collect();
        let key = self.chord(cfg, Hot::Rewind);
        if let Some(i) = r.choice(
            "Rewind",
            &format!(
                "How far you can go back: hold {key} to step back, release it to play \
                 on from there."
            ),
            &labels,
            cur,
        ) {
            let s = REWIND[i].0;
            cfg.machine.rewind = s > 0;
            if s > 0 {
                cfg.machine.rewind_secs = s;
            }
            self.emu(Cmd::RewindBuffer(cfg.machine.rewind_seconds()));
            self.config();
        }

        r.section("AUTO DETECTION");
        let d = cfg.machine.detect.clone();
        let mut nd = d.clone();
        if let Some(on) = r.toggle(
            "Auto detection",
            "Watches what the running program uses and sets the machine up for it. \
             Each answer is remembered for that program; your own choice always wins.",
            d.on,
        ) {
            nd.on = on;
        }
        let rows: [(&str, &str, bool); 6] = [
            (
                "Joystick port",
                "Moves pad 1 to the port the program reads (F9 changes it back, and \
                 that is remembered too).",
                d.joystick,
            ),
            (
                "PAL or NTSC",
                "Starts programs named or marked NTSC (or PAL) on that machine; \
                 suggests a restart when the screen says so.",
                d.video,
            ),
            (
                "Real 1541",
                "Suggests a real 1541 when the program sends code to the virtual drive.",
                d.drive,
            ),
            (
                "Paddles and mouse",
                "Suggests paddles when the program reads them.",
                d.pots,
            ),
            (
                "Keyboard games",
                "Suggests putting keys on the pad when the program only uses the keyboard.",
                d.keyboard,
            ),
            (
                "Light pen",
                "Suggests a light pen on the mouse when the program reads one.",
                d.light_pen,
            ),
        ];
        for (i, (label, help, on)) in rows.into_iter().enumerate() {
            if let Some(v) = r.toggle_on(label, help, on, d.on) {
                match i {
                    0 => nd.joystick = v,
                    1 => nd.video = v,
                    2 => nd.drive = v,
                    3 => nd.pots = v,
                    4 => nd.keyboard = v,
                    _ => nd.light_pen = v,
                }
            }
        }
        if nd != d {
            cfg.machine.detect = nd.clone();
            self.emu(Cmd::Detect(nd));
            self.config();
        }
        r.section("MODEM");
        let ifaces = [
            ("off", "Off"),
            ("userport", "User port (RS-232)"),
            ("swiftlink", "SwiftLink $DE00"),
            ("swiftlink-df", "SwiftLink $DF00"),
        ];
        let cur = ifaces
            .iter()
            .position(|i| i.0 == cfg.modem.interface)
            .unwrap_or(0);
        let labels: Vec<&str> = ifaces.iter().map(|i| i.1).collect();
        if let Some(i) = r.choice(
            "Modem",
            "Call today's Commodore BBSes over the internet: terminal programs dial \
             ATDT host:port or an entry of the phone book. User port: 300-2400 baud \
             (KERNAL OPEN 2,2, most terminal programs). SwiftLink: up to 38400 baud \
             (CCGMS, Novaterm, Striketerm).",
            &labels,
            cur,
        ) {
            cfg.modem.interface = ifaces[i].0.into();
            if cfg.modem.interface == "userport" && cfg.wic64.plugged {
                cfg.wic64.plugged = false;
                self.emu(Cmd::Wic64(None));
            }
            self.modem_changed(cfg);
        }
        if let Some(m) = &v.status.modem {
            let link = match &m.link {
                crate::modem_net::Link::Idle => "on hook".to_string(),
                crate::modem_net::Link::Dialing(n) => format!("dialing {n}"),
                crate::modem_net::Link::Connected(n) => {
                    format!("{n} · {} baud", m.baud)
                }
            };
            r.info("Line", &link);
        }
        if let Some(on) = r.toggle(
            "Modem sounds",
            "Dial tone, dialing and the handshake of a real modem.",
            cfg.modem.sound,
        ) {
            cfg.modem.sound = on;
            self.modem_changed(cfg);
        }
        if r.action(
            "Start terminal",
            "badline's own PETSCII terminal with the phone book: switches the modem to \
             SwiftLink $DE00 and restarts the C64. RETURN dials, F1 hangs up.",
            "",
        ) {
            if cfg.modem.interface != "swiftlink" {
                cfg.modem.interface = "swiftlink".into();
                self.modem_changed(cfg);
            }
            let book = cfg.modem.phonebook.clone();
            self.guarded(
                v.status,
                &[],
                false,
                false,
                Pending::Emu(Cmd::Terminal(book)),
            );
            if self.prompt.is_none() {
                self.open = false;
            }
        }
        if r.go(
            "Phone book",
            "BBSes the terminal programs can dial by number (ATDT 1 = first entry).",
            &format!("{} entries", cfg.modem.phonebook.len()),
        ) {
            menu.open(Sub::PhoneBook);
        }
        self.wic64_section(r, cfg, v);
    }

    fn wic64_section(&mut self, r: &mut Rows, cfg: &mut Config, v: &View) {
        r.section("WIC64");
        if let Some(on) = r.toggle(
            "WiC64",
            "The WiFi module on the user port: WiC64 programs and its portal load \
             programs, chat and read news over the internet (HTTP and TCP, the host's \
             network is its WiFi). Takes the user port from a user-port modem.",
            cfg.wic64.plugged,
        ) {
            cfg.wic64.plugged = on;
            if on && cfg.modem.interface == "userport" {
                cfg.modem.interface = "off".into();
                self.modem_changed(cfg);
            }
            let s = cfg.wic64.settings();
            self.emu(Cmd::Wic64(on.then_some(s)));
            self.config();
        }
        if let Some(w) = &v.status.wic64 {
            let state = match (&w.host, w.active) {
                (Some(h), true) => format!("busy · {h}"),
                (_, true) => "busy".into(),
                (Some(h), false) => format!("idle · last {h}"),
                (None, false) => "idle".into(),
            };
            r.info("Module", &state);
            // Programs set the server, time zone and token: keep them.
            if (
                w.settings.token.as_str(),
                w.settings.server.as_str(),
                w.settings.gmt_offset,
            ) != (
                cfg.wic64.token.as_str(),
                cfg.wic64.server.as_str(),
                cfg.wic64.gmt_offset,
            ) {
                cfg.wic64.update(&w.settings);
                self.config();
            }
        }
        if r.action(
            "Start portal",
            "Plugs the WiC64 in, restarts the C64 and loads the WiC64 portal from \
             x.wic64.net (login, programs, news, chat).",
            "",
        ) {
            if cfg.modem.interface == "userport" {
                cfg.modem.interface = "off".into();
                self.modem_changed(cfg);
            }
            cfg.wic64.plugged = true;
            let s = cfg.wic64.settings();
            self.config();
            self.guarded(
                v.status,
                &[],
                false,
                false,
                Pending::Emu(Cmd::Wic64Portal(s)),
            );
            if self.prompt.is_none() {
                self.open = false;
            }
        }
        r.info(
            "MAC address",
            if cfg.wic64.mac.is_empty() {
                "(made when plugged in)"
            } else {
                &cfg.wic64.mac
            },
        );
        let mut token = cfg.wic64.token.clone();
        if r.text(
            "Security token",
            "Appended to the MAC in portal requests (%mac) – the portal's login identity. \
             The portal sets it itself; enter a real WiC64's token to take over its \
             account.",
            &mut token,
            "(none)",
        ) {
            cfg.wic64.token = token.trim().to_string();
            if cfg.wic64.plugged {
                let s = cfg.wic64.settings();
                self.emu(Cmd::Wic64(Some(s)));
            }
            self.config();
        }
        r.info("Server", &cfg.wic64.server);
    }

    fn modem_changed(&mut self, cfg: &Config) {
        self.emu(Cmd::Modem(
            cfg.modem.interface(),
            cfg.modem.phonebook.clone(),
            cfg.modem.sound,
        ));
        self.config();
    }

    fn phone_book(&mut self, r: &mut Rows, menu: &mut Menu, cfg: &mut Config, _v: &View) {
        r.section("PHONE BOOK");
        let mut open = None;
        for (i, e) in cfg.modem.phonebook.iter().enumerate() {
            let name = if e.name.is_empty() {
                "(no name)"
            } else {
                &e.name
            };
            if r.item(
                &format!("{:>2}  {name}", i + 1),
                &e.host,
                "RETURN edits the entry. Terminal programs dial it with ATDT and its \
                 number.",
                false,
            ) == Act::Accept
            {
                open = Some(i);
            }
        }
        if let Some(i) = open {
            menu.open(Sub::Phone(i));
        }
        r.space();
        if r.action("Add an entry", "A new BBS at the end of the list.", "") {
            cfg.modem.phonebook.push(crate::modem_net::Entry {
                name: String::new(),
                host: String::new(),
                number: String::new(),
            });
            let i = cfg.modem.phonebook.len() - 1;
            menu.open(Sub::Phone(i));
        }
    }

    fn phone_entry(
        &mut self,
        r: &mut Rows,
        menu: &mut Menu,
        cfg: &mut Config,
        _v: &View,
        i: usize,
    ) {
        let Some(e) = cfg.modem.phonebook.get_mut(i) else {
            menu.close_sub();
            return;
        };
        r.section(&format!("ENTRY {}", i + 1));
        let mut changed = r.text(
            "Name",
            "Shown in the terminal's list.",
            &mut e.name,
            "(none)",
        );
        changed |= r.text(
            "Address",
            "host or host:port of the telnet BBS (port 23 when missing).",
            &mut e.host,
            "(none)",
        );
        changed |= r.text(
            "Number",
            "Optional: a phone number that dials this entry (ATDT 5551234).",
            &mut e.number,
            "(none)",
        );
        r.space();
        if r.action(
            "Remove this entry",
            "Takes the entry out of the phone book.",
            "",
        ) {
            cfg.modem.phonebook.remove(i);
            menu.close_sub();
            changed = true;
        }
        if changed {
            self.modem_changed(cfg);
        }
    }

    pub(super) fn tab_video(&mut self, r: &mut Rows, _menu: &mut Menu, cfg: &mut Config, v: &View) {
        r.section("PICTURE");
        let looks: Vec<&str> = crate::gui::crt::PRESETS.iter().map(|p| p.1).collect();
        let cur = crate::gui::crt::PRESETS
            .iter()
            .position(|p| p.0 == cfg.video.crt)
            .unwrap_or(0);
        let help = match crate::gui::crt::PRESETS[cur].0 {
            "off" => "Sharp pixels, as the VIC-II draws them.",
            "1084s" => {
                "Commodore 1084S monitor on S-Video: fine scanlines, slot mask, a little glow."
            }
            "tv" => "CRT television on composite: softer, colour fringes, curved.",
            "pvm" => "Studio monitor: very sharp, strong scanlines, aperture grille.",
            _ => "Light scanlines, no mask – for small displays.",
        };
        let key = self.chord(cfg, Hot::CycleCrt);
        if let Some(i) = r.choice("Look", &format!("{help}  Hotkey {key}"), &looks, cur) {
            cfg.video.crt = crate::gui::crt::PRESETS[i].0.into();
            r.peek = true;
            self.config();
        }
        let crops = [
            ("visible", "Visible 384×272"),
            ("full", "Full 504×312"),
            ("window", "Screen 320×200"),
            ("smart", "Smart"),
        ];
        let cur = crops
            .iter()
            .position(|c| c.0 == cfg.video.crop)
            .unwrap_or(0);
        let labels: Vec<&str> = crops.iter().map(|c| c.1).collect();
        if let Some(i) = r.choice(
            "Picture area",
            "Visible: what a monitor shows. Full: the whole signal. Screen: only the \
             text area. Smart: the screen plus whatever the program draws into the \
             border, adjusted smoothly.",
            &labels,
            cur,
        ) {
            cfg.video.crop = crops[i].0.into();
            r.peek = true;
            self.config();
        }
        let aspect = crate::gui::geometry::aspect(v.status.model);
        if let Some(i) = r.choice(
            "Shape",
            &format!(
                "True pixels: the C64's own pixel aspect ({aspect:.3}), round circles. \
                 4:3: stretched like most TVs showed it."
            ),
            &["True pixels", "4:3"],
            cfg.video.force_43 as usize,
        ) {
            cfg.video.force_43 = i == 1;
            r.peek = true;
            self.config();
        }
        if let Some(i) = r.choice(
            "Size",
            "Fill: as large as the window allows. Whole multiples: every C64 pixel \
             the same size (black bars around).",
            &["Fill the window", "Whole multiples"],
            cfg.video.integer_scale as usize,
        ) {
            cfg.video.integer_scale = i == 1;
            r.peek = true;
            self.config();
        }
        let names = badline_core::c64::palette::NAMES;
        let cur = names
            .iter()
            .position(|&n| n == cfg.video.palette)
            .unwrap_or(0);
        if let Some(i) = r.choice(
            "Colours",
            "Colodore: measured colours of a real C64 (PAL or NTSC, as the machine). \
             Colodore NTSC: always the NTSC colours. Pepto: the classic palette.",
            &["Colodore", "Colodore NTSC", "Pepto"],
            cur,
        ) {
            cfg.video.palette = names[i].into();
            r.peek = true;
            self.config();
        }
        let key = self.chord(cfg, Hot::Fullscreen);
        if let Some(_on) = r.toggle("Fullscreen", &format!("Hotkey {key}"), v.fullscreen) {
            self.actions.push(Action::Fullscreen);
        }
        let crt_on = crate::gui::crt::look(&cfg.video.crt).is_some();
        if let Some(on) = r.toggle(
            "CRT power-on",
            "With a CRT look: at the start and on power cycle the tube lights up from a \
             line and degausses (wobble, colours swim, the coil's hum).",
            cfg.video.crt_power_on,
        ) {
            cfg.video.crt_power_on = on;
            self.config();
        }
        let key = self.chord(cfg, Hot::Degauss);
        if r.action_on(
            "Degauss",
            &format!(
                "The monitor's degauss button – just for the fun of it. Needs a CRT look. \
                 Hotkey {key}"
            ),
            "",
            crt_on,
        ) {
            self.actions.push(Action::Degauss);
        }
        let key = self.chord(cfg, Hot::Hitboxes);
        if let Some(on) = r.toggle(
            "Sprite hitboxes",
            &format!(
                "A frame around every visible sprite with its number (a multiplexed \
                 sprite gets one per place) – for developers and the curious. Hotkey {key}"
            ),
            cfg.video.hitboxes,
        ) {
            cfg.video.hitboxes = on;
            self.config();
        }
        {
            use crate::gui::layerfx;
            let cur = layerfx::NAMES
                .iter()
                .position(|&n| n == cfg.video.layers)
                .unwrap_or(0);
            if let Some(i) = r.choice(
                "Layer effects",
                "The VIC-II knows where each pixel comes from: border, background, text \
                 and graphics, or a sprite. Each gets its own brightness and colour. \
                 Costs a little speed while on.",
                &layerfx::LABELS,
                cur,
            ) {
                cfg.video.layers = layerfx::NAMES[i].into();
                r.peek = true;
                self.config();
            }
            if cfg.video.layers == "custom" {
                for (g, name) in layerfx::GROUPS.iter().enumerate() {
                    for (k, what) in ["brightness", "colour"].into_iter().enumerate() {
                        let v = cfg.video.layer_custom[g][k] as f32;
                        if let Some(n) = r.slider(
                            &format!("{name} {what}"),
                            "Custom layer effect: 100 % = unchanged; colour 0 % = grey.",
                            v,
                            (0.0, 200.0, 10.0),
                            &format!("{v:.0} %"),
                        ) {
                            cfg.video.layer_custom[g][k] = n as u16;
                            r.peek = true;
                            self.config();
                        }
                    }
                }
            }
        }

        r.section("SMOOTH MOTION");
        if let Some(on) = r.toggle(
            "Anti-Micro-Stuttering",
            "When the display's refresh rate does not fit 50 Hz, neighbouring frames are \
             blended so motion stays even.",
            cfg.video.anti_stutter,
        ) {
            cfg.video.anti_stutter = on;
            self.config();
        }
        if let Some(on) = r.toggle(
            "Interlace blending",
            "Pixels that flicker between two colours every frame (interlaced pictures \
             like IFLI and NUFLI, flicker sprites) are shown as their mix – calm, as on \
             a CRT. Everything else stays sharp.",
            cfg.video.interlace_blend,
        ) {
            cfg.video.interlace_blend = on;
            self.config();
        }
        if let Some(on) = r.toggle(
            "Switch display mode",
            "While badline's window is on a display, that display runs the mode that \
             shows every C64 frame evenly (50 Hz, 100 Hz …), also one it does not \
             list when its range allows it. Back to the old mode on another display, \
             minimised, paused or when badline quits.",
            cfg.display.auto_mode,
        ) {
            cfg.display.auto_mode = on;
            self.config();
        }
        if let Some(on) = r.toggle(
            "Steady sound first",
            "For displays whose rate is not steady (screen recorders, remote desktops, \
             some laptops): the C64 runs by the clock and the sound alone, each refresh \
             shows the newest frame. Motion judders now and then instead of the sound.",
            cfg.display.free(),
        ) {
            cfg.display.sync = if on { "free" } else { "auto" }.into();
            self.config();
        }
        let key = self.chord(cfg, Hot::Bfi);
        if let Some(on) = r.toggle(
            "Black frame insertion",
            &format!(
                "Sharper motion like a CRT, but darker – and it flickers at 50 Hz: stop if \
                 it strains your eyes. Needs a fixed 100 Hz+ display. Hotkey {key}"
            ),
            cfg.display.bfi,
        ) {
            cfg.display.bfi = on;
            self.actions.push(Action::Bfi);
            self.config();
        }
        if cfg.display.bfi {
            let c = cfg.display.bfi_compensation;
            if let Some(n) = r.slider(
                "  Brightness",
                "100 % gives back what the black refreshes take. Slow (VA) panels lose \
                 more – up to 200 % helps there; bright colours then clip.",
                c,
                (0.0, 2.0, 0.1),
                &format!("{:.0} %", c * 100.0),
            ) {
                cfg.display.bfi_compensation = n;
                self.config();
            }
            if let Some(on) = r.toggle(
                "  Rolling scan",
                "From 200 Hz: lights the picture in bands like a CRT beam (experimental).",
                cfg.display.rolling_scan,
            ) {
                cfg.display.rolling_scan = on;
                self.config();
            }
        }
        let key = self.chord(cfg, Hot::DisplaySetup);
        if r.action(
            "Display setup",
            &format!(
                "Test picture: compare the ways to show 50 Hz on this display and tune \
                 the latency. Hotkey {key}"
            ),
            v.sync,
        ) {
            self.actions.push(Action::DisplaySetup);
        }
        if let Some(on) = r.toggle(
            "Suggest the setup",
            "Offer the display setup when the picture is not smooth.",
            cfg.display.setup_prompt,
        ) {
            cfg.display.setup_prompt = on;
            self.config();
        }

        r.section("ON th::screen()");
        if let Some(on) = r.toggle(
            "Status line",
            "Drives, tape, ports, speed and fps in the border at the bottom.",
            cfg.video.status_line,
        ) {
            cfg.video.status_line = on;
            self.config();
        }
        if let Some(on) = r.toggle(
            "Messages",
            "Short messages, warp and pause at the top left of the picture.",
            cfg.video.osd,
        ) {
            cfg.video.osd = on;
            self.config();
        }
        let key = self.chord(cfg, Hot::Telemetry);
        if let Some(on) = r.toggle(
            "Display telemetry",
            &format!("Strategy, rates, jitter, speed and audio at the top right. Hotkey {key}"),
            cfg.video.telemetry,
        ) {
            cfg.video.telemetry = on;
            self.config();
        }

        r.section("PICTURES AND VIDEOS");
        let key = self.chord(cfg, Hot::Screenshot);
        if r.action(
            "Screenshot",
            &format!("A PNG of the picture area chosen above. Hotkey {key}"),
            "",
        ) {
            self.actions.push(Action::Screenshot);
        }
        let key = self.chord(cfg, Hot::Rip);
        if r.action(
            "Rip graphics and music",
            &format!(
                "Watches the program for 10 s and saves its character sets, bitmaps, \
                 sprites and music (PSID) into a rip-… folder. Hotkey {key}"
            ),
            "",
        ) {
            self.actions.push(Action::Rip);
        }
        let key = self.chord(cfg, Hot::Record);
        let rec = v.status.recording;
        if r.action(
            if rec.is_some() {
                "Stop recording"
            } else {
                "Record video"
            },
            &format!(
                "An MP4 video (H.264 + AAC) of the picture area chosen above, pixels \
                 sharp at about 1080 lines, sound in sync. Warp is left out. Hotkey {key}"
            ),
            &rec.map(|s| format!("● {}:{:02}", s as u64 / 60, s as u64 % 60))
                .unwrap_or_default(),
        ) {
            self.actions.push(Action::Record);
        }
        if let Some(on) = r.toggle(
            "Record the window",
            "On: the video shows the window as it is – menu, panels, scope, CRT look – \
             at its size (scaled to at most 1920×1200). Off: the C64 picture alone, \
             pixels sharp.",
            cfg.video.record_window,
        ) {
            cfg.video.record_window = on;
            self.actions.push(Action::Config);
        }
        const REPLAY: [u32; 5] = [0, 15, 30, 60, 120];
        let cur = REPLAY
            .iter()
            .position(|&s| s == cfg.video.replay_seconds())
            .unwrap_or(2);
        if let Some(i) = r.choice(
            "Instant replay",
            "Keeps the last seconds of play (a few MB of memory), so a great moment or \
             a bug can still be saved as a video afterwards.",
            &["off", "15 s", "30 s", "60 s", "2 min"],
            cur,
        ) {
            cfg.video.replay_secs = REPLAY[i];
            self.emu(Cmd::ReplayBuffer(cfg.video.replay_seconds()));
            self.config();
        }
        if cfg.video.replay_seconds() > 0 {
            let key = self.chord(cfg, Hot::SaveReplay);
            if r.action(
                "Save instant replay",
                &format!(
                    "Saves the last {} s as an MP4 video, like the recording above. \
                     Hotkey {key}",
                    cfg.video.replay_seconds()
                ),
                "",
            ) {
                self.actions.push(Action::SaveReplay(false));
            }
            if r.action(
                "Save instant replay as GIF",
                "An animated GIF without sound, twice the C64 size – for forums and \
                 chats that show GIFs right away.",
                "",
            ) {
                self.actions.push(Action::SaveReplay(true));
            }
        }
        let mut dir = cfg.video.screenshot_dir().display().to_string();
        if r.text(
            "Folder",
            "Where screenshots, videos and rips go. Empty = the default folder.",
            &mut dir,
            "",
        ) {
            let d = dir.trim();
            cfg.video.screenshot_dir = (!d.is_empty()).then(|| PathBuf::from(d));
            self.config();
        }
    }

    pub(super) fn tab_audio(&mut self, r: &mut Rows, _menu: &mut Menu, cfg: &mut Config, v: &View) {
        r.section("SOUND");
        if !v.status.has_audio {
            r.info_color("Audio device", "none – running silent", th::warn());
        }
        let vol = cfg.audio.volume.min(100) as f32;
        if let Some(n) = r.slider(
            "Volume",
            "Volume of the C64's sound.",
            vol,
            (0.0, 100.0, 5.0),
            &format!("{vol:.0} %"),
        ) {
            cfg.audio.volume = n as u8;
            self.emu(Cmd::Volume(volume(cfg)));
            self.config();
        }
        let key = self.chord(cfg, Hot::Mute);
        if let Some(on) = r.toggle("Mute", &format!("Hotkey {key}"), cfg.audio.mute) {
            cfg.audio.mute = on;
            self.emu(Cmd::Volume(volume(cfg)));
            self.config();
        }
        let boards = [
            (Board::Auto, "Auto"),
            (Board::B250407, "250407 – breadbin"),
            (Board::B250469, "250469 – C64C"),
            (Board::Off, "Off – raw chip"),
        ];
        let b = cfg.audio.board();
        let cur = boards.iter().position(|x| x.0 == b).unwrap_or(0);
        let labels: Vec<&str> = boards.iter().map(|x| x.1).collect();
        if let Some(i) = r.choice(
            "Output stage",
            "The C64 board between the SID and the A/V jack shapes the sound. Auto: \
             the board that came with the SID chip.",
            &labels,
            cur,
        ) {
            let b = boards[i].0;
            cfg.audio.board = b.name().into();
            self.emu(Cmd::Board(b));
            self.config();
        }
        if let Some(on) = r.toggle(
            "Digi boost",
            "8580 mod that makes samples played through the volume register audible.",
            cfg.audio.digiboost,
        ) {
            cfg.audio.digiboost = on;
            self.emu(Cmd::Digiboost(on));
            self.config();
        }
        if let Some(on) = r.toggle(
            "Keep the pitch",
            "A display lock can run the C64 up to 1 % slow or fast. Off: the music plays \
             that much lower/higher. On: a time stretch keeps the pitch (~20 ms more \
             latency).",
            cfg.audio.keep_pitch,
        ) {
            cfg.audio.keep_pitch = on;
            self.emu(Cmd::KeepPitch(on));
            self.config();
        }
        let key = self.chord(cfg, Hot::Scope);
        if let Some(on) = r.toggle(
            "SID oscilloscope",
            &format!(
                "The three voices and the mixed output as traces over the picture, \
                 triggered so a steady tone stands still. Hotkey {key}"
            ),
            cfg.audio.scope,
        ) {
            cfg.audio.scope = on;
            self.emu(Cmd::Scope(on));
            self.config();
        }
        r.section("NOW");
        let st = v.status;
        let ms = st.fill as f32 * 1000.0 / st.audio_rate.max(1) as f32;
        let dev = (st.rate as f64 / st.audio_rate.max(1) as f64 - 1.0) * 100.0;
        r.info("Rate", &format!("{} Hz {dev:+.2} %", st.audio_rate));
        r.info("Buffer", &format!("{ms:.1} ms"));
        r.info("Underruns", &st.underruns.to_string());
    }

    pub(super) fn tab_input(&mut self, r: &mut Rows, menu: &mut Menu, cfg: &mut Config, v: &View) {
        match menu.sub() {
            Sub::Hotkeys => return self.hotkeys(r, menu, cfg),
            Sub::Keymap => return self.keymap_page(r, cfg),
            Sub::Pad(n) => return self.pad_page(r, menu, cfg, v, n),
            _ => {}
        }
        self.pad_test = None;
        r.section("JOYSTICKS");
        for port in 0..2 {
            let pad = (0..v.pads.len().min(2))
                .find(|&n| crate::gui::pads::port_of_pad(n, cfg.input.swap_ports) == port);
            let mut s = pad.map_or("—".to_string(), |n| format!("Pad {}", n + 1));
            if cfg.input.numpad_joystick
                && cfg.input.keyboard != KeyboardMode::Keyrah
                && crate::gui::pads::port_of_pad(0, cfg.input.swap_ports) == port
            {
                s.push_str(" + numpad");
            }
            r.info(&format!("Port {}", port + 1), &s);
        }
        let key = self.chord(cfg, Hot::SwapPorts);
        if let Some(on) = r.toggle(
            "Swap ports",
            &format!(
                "Normally pad 1 plays in port 2 (most games) and pad 2 in port 1. \
                 Hotkey {key}"
            ),
            cfg.input.swap_ports,
        ) {
            cfg.input.swap_ports = on;
            self.config();
        }
        let keyrah = cfg.input.keyboard == KeyboardMode::Keyrah;
        if let Some(on) = r.toggle_on(
            "Numpad joystick",
            "Numpad 8/2/4/6 and the diagonals move, 5, 0 or right Ctrl fire – in the \
             port of pad 1.",
            cfg.input.numpad_joystick,
            !keyrah,
        ) {
            cfg.input.numpad_joystick = on;
            self.config();
        }
        let names = badline_core::c64::input::PotDevice::NAMES;
        let labels = ["Joystick only", "Paddles", "Mouse 1351", "Koala Pad"];
        for port in 0..2 {
            let cur = names
                .iter()
                .position(|&n| n == cfg.input.port_devices[port])
                .unwrap_or(0);
            if let Some(i) = r.choice(
                &format!("Port {} device", port + 1),
                "Plugged in next to the joystick. A mouse, paddles or the Koala Pad \
                 follow the PC mouse once you click into the picture.",
                &labels[..names.len().min(labels.len())],
                cur,
            ) {
                cfg.input.port_devices[port] = names[i].to_string();
                self.emu(Cmd::PortDevice(port, cfg.input.port_device(port)));
                self.config();
            }
        }
        {
            use crate::gui::pen;
            let cur = pen::NAMES
                .iter()
                .position(|&n| n == cfg.input.lightpen)
                .unwrap_or(0);
            if let Some(i) = r.choice(
                "Light pen / gun",
                "In port 1, aimed with the mouse pointer – it hits exactly the C64 pixel \
                 under the pointer, no calibration. Left button = pen button or trigger \
                 (right = the Inkwell's second button). Like the real thing it only sees \
                 pixels brighter than black.",
                &pen::LABELS,
                cur,
            ) {
                cfg.input.lightpen = pen::NAMES[i].to_string();
                self.config();
            }
        }
        if (0..2).any(|p| crate::gui::mouse::drives(&cfg.input.port_device(p))) {
            let s = cfg.input.mouse_speed as f32;
            let key = self.chord(cfg, Hot::MouseCapture);
            if let Some(n) = r.slider(
                "Mouse speed",
                &format!(
                    "Click into the picture to capture the mouse (1351: buttons = fire / \
                     up; paddles: x = A, y = B). Middle click or {key} releases it."
                ),
                s,
                (25.0, 400.0, 25.0),
                &format!("{s:.0} %"),
            ) {
                cfg.input.mouse_speed = n as u16;
                self.config();
            }
        }
        if v.pads.is_empty() {
            r.info("Gamepads", "none connected");
        }
        for (n, name) in v.pads.iter().enumerate() {
            if r.go(
                &format!("Pad {}", n + 1),
                "Buttons, stick dead zone and autofire of this pad model.",
                name,
            ) {
                menu.open(Sub::Pad(n));
            }
        }

        r.section("KEYBOARD");
        let modes: Vec<&str> = KeyboardMode::ALL.iter().map(|m| m.label()).collect();
        let cur = KeyboardMode::ALL
            .iter()
            .position(|&m| m == cfg.input.keyboard)
            .unwrap_or(0);
        if let Some(i) = r.choice(
            "Keyboard",
            "Symbolic: types what the PC key says (any layout). Positional: C64 keys in \
             the places of a US PC keyboard. Keyrah V2: an original C64 keyboard.",
            &modes,
            cur,
        ) {
            cfg.input.keyboard = KeyboardMode::ALL[i];
            self.config();
        }
        let n = cfg.keymap.get(cfg.input.keyboard).len();
        if r.go(
            "Keyboard mapping",
            "Put C64 keys on other PC keys (mouse and keyboard).",
            &if n == 0 {
                "standard".to_string()
            } else {
                format!("{n} changed")
            },
        ) {
            menu.open(Sub::Keymap);
        }
        if r.go(
            "Hotkeys",
            "Keys and pad buttons for warp, fullscreen, states, rewind …",
            &format!("{} actions", Hot::ALL.len()),
        ) {
            menu.open(Sub::Hotkeys);
        }
        self.agent_section(r, cfg);
    }

    /// AI agent (#109): coach backend, practice threads, hand back, pacing.
    fn agent_section(&mut self, r: &mut Rows, cfg: &mut Config) {
        use crate::gui::agent::AgentConfig;
        r.section("AI AGENT");
        let before: AgentConfig = cfg.agent.clone();
        let panel = self.chord(cfg, Hot::AgentPanel);
        let hand = self.chord(cfg, Hot::AgentHandBack);
        let a = &mut cfg.agent;
        let backends = ["Claude Code", "Other CLI agent", "None (remembered rules)"];
        let help = format!(
            "Studies your play and writes the rules (None: no coach, the agent plays \
             what it remembered). Claude Code runs with your own \
             login; badline stores no keys. Panel {panel}, hand over {hand}."
        );
        if let Some(i) = r.choice(
            "Coach",
            &help,
            &backends,
            match a.backend.as_str() {
                "command" => 1,
                "none" => 2,
                _ => 0,
            },
        ) {
            a.backend = ["claude", "command", "none"][i].into();
        }
        let models = [
            ("", "Default"),
            ("haiku", "Haiku"),
            ("sonnet", "Sonnet"),
            ("opus", "Opus"),
        ];
        let cur = models.iter().position(|m| m.0 == a.model).unwrap_or(0);
        let labels: Vec<&str> = models.iter().map(|m| m.1).collect();
        if let Some(i) = r.choice(
            "Claude model",
            "Faster models answer sooner; bigger ones find the game's secrets better.",
            &labels,
            cur,
        ) {
            a.model = models[i].0.into();
        }
        let gaps = [15u32, 30, 60, 120];
        let cur = gaps.iter().position(|&g| g == a.interval).unwrap_or(1);
        let labels: Vec<String> = gaps.iter().map(|g| format!("{g} s")).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        if let Some(i) = r.choice(
            "Coach turns",
            "Least time between two turns of the coach (each turn uses your plan's quota).",
            &labels,
            cur,
        ) {
            a.interval = gaps[i];
        }
        let idles = [0u32, 10, 30, 60];
        let cur = idles.iter().position(|&g| g == a.idle_back).unwrap_or(0);
        let labels = ["Only by hotkey", "After 10 s", "After 30 s", "After 60 s"];
        if let Some(i) = r.choice(
            "Hand over",
            "When you stop playing, the agent may take over by itself. Any input takes \
             control back.",
            &labels,
            cur,
        ) {
            a.idle_back = idles[i];
        }
        let cores = [0u32, 1, 2, 4, 8];
        let cur = cores.iter().position(|&c| c == a.cores).unwrap_or(0);
        let labels = ["Auto (half)", "1", "2", "4", "8"];
        if let Some(i) = r.choice(
            "Practice threads",
            "Cores the agent may use to try rule variants on copies of your game in \
             warp (your game keeps priority).",
            &labels,
            cur,
        ) {
            a.cores = cores[i];
        }
        let mut cmd = a.command.clone();
        if r.text(
            "Agent command",
            "Other CLI agent: a shell command per turn – message on stdin, thoughts on \
             stdout, badline's MCP server in $BADLINE_MCP_URL / _TOKEN / _CONFIG.",
            &mut cmd,
            "(none)",
        ) {
            a.command = cmd.trim().to_string();
        }
        if cfg.agent != before {
            self.emu(Cmd::Agent(crate::gui::agent::AgentCmd::Config(
                cfg.agent.clone(),
            )));
            self.config();
        }
    }

    fn hotkeys(&mut self, r: &mut Rows, menu: &mut Menu, cfg: &mut Config) {
        r.section("HOTKEYS");
        if let Some(i) = menu.chosen("hotkey")
            && let Some(h) = self.hot_menu
        {
            match i {
                0 => self.capture = Some((h, false)),
                1 => self.capture = Some((h, true)),
                _ => {
                    cfg.hotkeys.set_chords(h, Vec::new());
                    cfg.hotkeys.set_pad(h, String::new());
                    self.config();
                }
            }
        }
        for h in Hot::ALL {
            let waiting = |pad| self.capture == Some((h, pad));
            let keys = if waiting(false) {
                "press a key … (ESC cancels)".to_string()
            } else {
                let k = cfg.hotkeys.chords(h).join(" / ");
                if k.is_empty() { "–".into() } else { k }
            };
            let pad = if waiting(true) {
                "press a pad button …".to_string()
            } else {
                match cfg.hotkeys.pad_button(h) {
                    p if p.is_empty() => String::new(),
                    p => format!("   pad {p}"),
                }
            };
            match r.item(
                h.label(),
                &format!("{keys}{pad}"),
                "RETURN: press the new key. More: pad button or remove.",
                true,
            ) {
                Act::Accept => {
                    self.capture = Some((h, false));
                    self.map_capture = None;
                }
                Act::More => {
                    self.hot_menu = Some(h);
                    menu.popup(
                        "hotkey",
                        h.label(),
                        vec![
                            "Set the key".into(),
                            "Set the pad button".into(),
                            "Remove both".into(),
                        ],
                    );
                }
                _ => {}
            }
        }
        r.space();
        if r.action(
            "Show the hotkeys at start",
            "",
            if cfg.ui.start_hints { "On" } else { "Off" },
        ) {
            cfg.ui.start_hints = !cfg.ui.start_hints;
            self.config();
        }
        if r.action(
            "Back to the defaults",
            "All keys and pad buttons as shipped.",
            "",
        ) {
            cfg.hotkeys.reset();
            self.capture = None;
            self.config();
        }
    }

    /// Keymap overrides of the current keyboard mode (#16): click a C64 key in
    /// the picture, then press the PC key that should type it.
    fn keymap_page(&mut self, r: &mut Rows, cfg: &mut Config) {
        use crate::gui::keymap::{C64_LAYOUT, parse_target};
        use egui::{Align2, FontId, Rect, Sense, pos2, vec2};
        let mode = cfg.input.keyboard;
        r.section(&format!("{} KEYBOARD", mode.label().to_uppercase()));
        let map = cfg.keymap.get(mode).clone();
        // C64 keys an override points at (highlighted).
        let used: Vec<String> = map
            .values()
            .map(|v| {
                v.to_ascii_uppercase()
                    .trim_start_matches("SHIFT+")
                    .to_string()
            })
            .collect();
        let m = r.m;
        let avail = r.ui.available_width() - m.ch;
        let unit = (avail / 16.5).min(m.row * 1.3).floor();
        let key_h = (unit * 0.85).floor();
        let font = FontId::new((m.body * 0.8).min(unit * 0.45), super::menu::body_family());
        let (area, _) = r.ui.allocate_exact_size(
            vec2(avail, C64_LAYOUT.len() as f32 * unit + m.body * 0.5),
            Sense::hover(),
        );
        let p = r.ui.painter().clone();
        let mut clicked = None;
        for (row, keys) in C64_LAYOUT.iter().enumerate() {
            let mut x = area.left() + m.ch * 0.5 + if keys.len() == 1 { unit * 3.0 } else { 0.0 };
            let y = area.top() + row as f32 * unit;
            for &(name, label, w) in *keys {
                let kr = Rect::from_min_size(pos2(x, y), vec2(unit * w - 3.0, key_h));
                x += unit * w;
                let target = if self.map_shift && name != "RESTORE" {
                    format!("SHIFT+{name}")
                } else {
                    name.to_string()
                };
                let resp =
                    r.ui.interact(kr, r.ui.scope_id().with(("key", name)), Sense::click());
                let waiting = self.map_capture.as_deref() == Some(target.as_str());
                let (fill, fg) = if waiting {
                    (th::label(), th::screen())
                } else if resp.hovered() {
                    (th::line(), th::text())
                } else if used.iter().any(|u| u == name) {
                    (th::screen(), th::warn())
                } else {
                    (th::screen(), th::text())
                };
                p.rect_filled(kr, 0.0, fill);
                p.rect_stroke(kr, 0.0, (1.0, th::label()), egui::StrokeKind::Inside);
                p.text(kr.center(), Align2::CENTER_CENTER, label, font.clone(), fg);
                if resp.clicked() {
                    clicked = Some(target);
                }
            }
        }
        if let Some(t) = clicked {
            self.capture = None;
            self.map_capture = Some(t);
        }
        if let Some(t) = &self.map_capture {
            let what = if t == "NONE" {
                "switch off".to_string()
            } else {
                t.clone()
            };
            r.info_color(
                "Waiting",
                &format!("press the PC key for {what} … (ESC cancels)"),
                th::warn(),
            );
        } else {
            r.note(
                "  Click a C64 key, then press the PC key that should type it.",
                th::section(),
            );
        }
        if let Some(on) = r.toggle(
            "With SHIFT",
            "The clicked C64 key is typed together with SHIFT.",
            self.map_shift,
        ) {
            self.map_shift = on;
        }
        if r.action(
            "Switch a PC key off",
            "The next PC key you press types nothing on the C64.",
            "",
        ) {
            self.map_capture = Some("NONE".into());
        }
        let mut changed = false;
        if !map.is_empty() {
            r.section("CHANGED KEYS");
            for (pc, target) in &map {
                let ok = parse_target(target).is_some()
                    && crate::gui::keymap::pc_key_by_name(pc).is_some();
                let shown = if target.eq_ignore_ascii_case("none") {
                    "(nothing)".to_string()
                } else if ok {
                    format!("→ {target}")
                } else {
                    format!("→ {target} (not understood, ignored)")
                };
                if r.item(pc, &shown, "RETURN removes this change.", false) == Act::Accept {
                    cfg.keymap.get_mut(mode).remove(pc);
                    changed = true;
                }
            }
            if r.action(
                "Back to the standard map",
                "Removes all changes of this keyboard mode.",
                "",
            ) {
                cfg.keymap.get_mut(mode).clear();
                changed = true;
            }
        }
        if changed {
            self.config();
        }
    }

    /// Mapping of connected pad `n` (#15): live test, stick, autofire, one row per
    /// button, the state hotkeys. Stored per pad model.
    fn pad_page(&mut self, r: &mut Rows, menu: &mut Menu, cfg: &mut Config, v: &View, n: usize) {
        use crate::gui::padmap::{self, PadFn};
        let Some(model) = v.pads.get(n).cloned() else {
            // Unplugged while its page was open.
            self.pad_test = None;
            menu.close_sub();
            return;
        };
        if self
            .pad_test
            .is_some_and(|(p, t)| p != n || t.elapsed() > std::time::Duration::from_secs(3))
        {
            self.pad_test = None;
        }
        let (held, stick) = v.pad_live.get(n).cloned().unwrap_or_default();
        let mut map = cfg.pad_map(&model);
        let before = map.clone();
        let port = crate::gui::pads::port_of_pad(n, cfg.input.swap_ports) + 1;
        r.section(&format!("PAD {}", n + 1));
        r.info("Model", &model);
        r.info(
            "Plays in",
            &if n < 2 {
                format!("port {port}")
            } else {
                "nothing (only two pads play)".into()
            },
        );

        r.section("TEST");
        let testing = self.pad_test.is_some();
        if r.action(
            "Test the pad",
            "Press buttons and move the stick: the picture shows what the C64 \
             gets. Ends 3 seconds after the last input, or with RETURN / ESC.",
            if testing {
                "testing … (pad input goes here)"
            } else {
                ""
            },
        ) {
            self.pad_test = if testing {
                None
            } else {
                Some((n, std::time::Instant::now()))
            };
        }
        self.pad_picture(r, &map, &held, stick);

        r.section("STICK AND AUTOFIRE");
        if let Some(on) = r.toggle(
            "Left stick",
            "The left stick moves the joystick (8 directions), besides the d-pad.",
            map.left_stick,
        ) {
            map.left_stick = on;
        }
        if let Some(d) = r.slider(
            "Dead zone",
            "How far the stick must move before the joystick reacts. Larger = calmer, \
             smaller = quicker.",
            map.deadzone as f32,
            (5.0, 80.0, 5.0),
            &format!("{} %", map.deadzone),
        ) {
            map.deadzone = d as u8;
        }
        if let Some(a) = r.slider(
            "Autofire rate",
            "Shots per second of the Autofire button.",
            map.autofire as f32,
            (2.0, 25.0, 1.0),
            &format!("{} / s", map.autofire),
        ) {
            map.autofire = a as u8;
        }

        r.section("BUTTONS");
        let fns = PadFn::all();
        let mut labels: Vec<String> = vec!["—".into()];
        labels.extend(fns.iter().map(PadFn::label));
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        for (name, _) in padmap::BUTTONS {
            let hot = Hot::ALL
                .into_iter()
                .find(|&h| cfg.hotkeys.pad_button(h).eq_ignore_ascii_case(name));
            let label = pad_button_label(name);
            if let Some(h) = hot {
                r.info_color(label, &format!("hotkey: {}", h.label()), th::section());
                continue;
            }
            let cur = map
                .function(name)
                .and_then(|f| fns.iter().position(|x| *x == f))
                .map_or(0, |i| i + 1);
            if let Some(i) = r.choice(
                label,
                "←/→ chooses what this button does on the C64.",
                &labels,
                cur,
            ) {
                map.set(name, if i == 0 { None } else { Some(&fns[i - 1]) });
            }
        }

        r.section("STATES ON THE PAD");
        let mut names: Vec<&str> = vec!["—"];
        names.extend(crate::gui::hotkeys::PAD_BUTTONS.iter().map(|b| b.0));
        for (h, label, help) in [
            (
                Hot::SaveState,
                "Save state",
                "Pad button that saves the machine (for every pad; it stops being a \
                 C64 button).",
            ),
            (
                Hot::LoadState(1),
                "Load newest state",
                "Pad button that loads the newest saved state (for every pad).",
            ),
        ] {
            let b = cfg.hotkeys.pad_button(h);
            let cur = names
                .iter()
                .position(|x| x.eq_ignore_ascii_case(&b))
                .unwrap_or(0);
            if let Some(i) = r.choice(label, help, &names, cur) {
                let b = if i == 0 { "" } else { names[i] };
                cfg.hotkeys.set_pad(h, b.to_string());
                self.config();
            }
        }

        r.space();
        if r.action(
            "Back to the standard mapping",
            "d-pad + left stick move, South fires, East jumps, West autofires, North \
             is SPACE.",
            "",
        ) {
            map = padmap::PadMap::default();
        }
        if map != before {
            cfg.pads.insert(model, map);
            self.config();
        }
    }

    /// Live picture of a pad: stick with its dead zone, the joystick it gives and
    /// the held buttons.
    fn pad_picture(
        &self,
        r: &mut Rows,
        map: &crate::gui::padmap::PadMap,
        held: &[&'static str],
        stick: (f32, f32),
    ) {
        use badline_core::c64::input::{JOY_DOWN, JOY_FIRE, JOY_LEFT, JOY_RIGHT, JOY_UP};
        use egui::{Align2, FontId, Sense, Stroke, pos2, vec2};
        let m = r.m;
        let out = crate::gui::padmap::eval(map, held.iter().copied(), stick, 0.0);
        let size = m.row * 3.0;
        let (area, _) = r.ui.allocate_exact_size(
            vec2(r.ui.available_width(), size + m.body * 0.6),
            Sense::hover(),
        );
        let p = r.ui.painter().clone();
        let c = pos2(area.left() + m.ch + size / 2.0, area.top() + size / 2.0);
        let rad = size / 2.0;
        p.circle_stroke(c, rad, Stroke::new(1.0, th::label()));
        p.circle_filled(c, rad * map.deadzone as f32 / 100.0, th::line());
        let dot = c + vec2(stick.0.clamp(-1.0, 1.0), -stick.1.clamp(-1.0, 1.0)) * rad;
        p.circle_filled(dot, m.body * 0.3, th::text());
        let font = FontId::new(m.body, super::menu::body_family());
        let x = c.x + rad + m.ch * 3.0;
        let dirs = [
            (JOY_UP, "UP"),
            (JOY_DOWN, "DOWN"),
            (JOY_LEFT, "LEFT"),
            (JOY_RIGHT, "RIGHT"),
            (JOY_FIRE, "FIRE"),
        ];
        let mut joy: Vec<&str> = dirs
            .iter()
            .filter(|(b, _)| out.joy & b != 0)
            .map(|d| d.1)
            .collect();
        if out.pot[0] {
            joy.push("FIRE2");
        }
        if out.pot[1] {
            joy.push("FIRE3");
        }
        let keys: Vec<String> = out.keys.iter().map(|k| format!("key {k}")).collect();
        joy.extend(keys.iter().map(String::as_str));
        let line = |y: f32, label: &str, value: &str| {
            p.text(
                pos2(x, y),
                Align2::LEFT_TOP,
                label,
                font.clone(),
                th::label(),
            );
            p.text(
                pos2(x + m.ch * 10.0, y),
                Align2::LEFT_TOP,
                value,
                font.clone(),
                th::text(),
            );
        };
        let shown = |v: &[&str]| {
            if v.is_empty() {
                "—".to_string()
            } else {
                v.join(" ")
            }
        };
        line(area.top(), "C64 gets", &shown(&joy));
        let held_labels: Vec<&str> = held.iter().map(|b| pad_button_label(b)).collect();
        line(area.top() + m.row, "Held", &shown(&held_labels));
        line(
            area.top() + m.row * 2.0,
            "Stick",
            &format!("{:+.2} {:+.2}", stick.0, stick.1),
        );
    }

    pub(super) fn tab_system(
        &mut self,
        r: &mut Rows,
        _menu: &mut Menu,
        cfg: &mut Config,
        v: &View,
    ) {
        use crate::gui::syscheck::Level;
        match _menu.sub() {
            Sub::Feedback => return self.feedback_page(r, _menu, v),
            Sub::Topic(i) => return self.topic_page(r, _menu, v, i),
            Sub::Licenses => return self.licenses_page(r),
            _ => {}
        }
        if crate::gui::feedback::tester_mode() {
            let store = self.feedback_store();
            let (n, crashes) = (store.topics.len(), store.crashes().len());
            r.section("TESTER FEEDBACK");
            let mut summary = match n {
                0 => "none yet".to_string(),
                1 => "1 topic".to_string(),
                n => format!("{n} topics"),
            };
            if crashes > 0 {
                summary.push_str(&format!(", {crashes} crash report(s)"));
            }
            if r.go(
                "Feedback",
                "badline is being tested until 1.0. Note anything odd as a topic, then \
                 make one package (ZIP) with your topics and a system report and send \
                 it to whoever gave you badline.",
                &summary,
            ) {
                _menu.open(Sub::Feedback);
            }
        }
        r.section("SYSTEM CHECK");
        for c in v.checks {
            let color = if c.level == Level::Ok {
                th::text()
            } else {
                th::warn()
            };
            r.info_color(c.what, &c.detail, color);
            if let Some(a) = c.advice {
                r.note(&format!("  → {a}"), th::warn());
            }
            if c.fetch_roms
                && r.action(
                    "  Download ROMs",
                    "Fetches the stock KERNAL, BASIC, character and 1541 DOS ROMs \
                     (checksum-verified).",
                    "",
                )
            {
                self.actions.push(Action::FetchRoms);
            }
        }

        r.section("PERFORMANCE");
        r.info("Display", &format!("{:.0} fps", v.fps));
        r.info("Sync", v.sync);

        r.section("BADLINE");
        r.info("Version", crate::update::CURRENT);
        if r.go(
            "Licenses",
            "badline is free software (MIT or Apache-2.0). This page lists the licenses \
             of the open-source components built into it.",
            "MIT / Apache-2.0",
        ) {
            _menu.open(Sub::Licenses);
        }
        let busy = matches!(
            self.update,
            UpdateView::Checking | UpdateView::Installing(_)
        );
        let status = match &self.update {
            UpdateView::Idle => String::new(),
            UpdateView::Checking => "checking …".into(),
            UpdateView::Newest => "this is the newest version".into(),
            UpdateView::Available { tag, .. } => format!("{tag} is available"),
            UpdateView::Installing(tag) => format!("downloading {tag} …"),
            UpdateView::Installed(tag) => format!("{tag} installed"),
            UpdateView::Failed(e) => e.clone(),
        };
        if r.action_on(
            "Check for updates",
            "Asks github.com for the newest release – only when you choose this.",
            &status,
            !busy,
        ) {
            self.actions.push(Action::CheckUpdate);
        }
        match self.update.clone() {
            UpdateView::Available { tag, page, can } => match can {
                Ok(()) => {
                    if r.action(
                        &format!("Update to {tag}"),
                        "Downloads, verifies and installs it; used from the next start.",
                        "",
                    ) {
                        self.actions.push(Action::InstallUpdate);
                    }
                }
                Err(why) => r.note(
                    &format!(
                        "Not updating itself: {why}. Update it the way it was installed, \
                         or download it from {page}"
                    ),
                    th::warn(),
                ),
            },
            UpdateView::Installed(_)
                if r.action("Restart now", "Quits and starts the new version.", "") =>
            {
                self.actions.push(Action::RestartUpdated);
            }
            _ => {}
        }
        if cfg!(target_os = "linux")
            && let Some(on) = r.toggle(
                "In the app menu",
                "~/.local/share/applications/badline.desktop and the icon.",
                cfg.ui.app_menu,
            )
        {
            cfg.ui.app_menu = on;
            self.actions.push(Action::AppMenu);
            self.config();
        }
        if let Some(on) = r.toggle(
            "Hotkeys at start",
            "A card with the most important hotkeys for a few seconds after the start.",
            cfg.ui.start_hints,
        ) {
            cfg.ui.start_hints = on;
            self.config();
        }
        {
            let labels = th::THEMES.map(|t| t.label);
            if let Some(i) = r.choice(
                "Theme",
                "Colours of this menu, the notices and the status line. The C64 picture \
                 itself stays as it is.",
                &labels,
                th::index(&cfg.ui.theme),
            ) {
                cfg.ui.theme = th::THEMES[i].name.to_string();
                self.config();
            }
        }
        if let Some(on) = r.toggle(
            "Easter eggs",
            "Now and then a little joke about Commodore and the 80s as a notice. \
             Nothing changes in the emulation.",
            cfg.ui.easter_eggs,
        ) {
            cfg.ui.easter_eggs = on;
            self.config();
        }
        r.space();
        if r.action(
            "Quit badline",
            "Asks first when disks, tape or flash have unsaved changes.",
            "",
        ) {
            self.request_quit(v.status);
        }
    }

    /// Licenses of badline and of the components built into it.
    fn licenses_page(&mut self, r: &mut Rows) {
        use crate::licenses;
        r.section("LICENSES");
        r.info("badline", "MIT or Apache-2.0");
        r.info("Built in", licenses::components());
        if r.action(
            "Open the full texts",
            "Writes THIRD-PARTY-LICENSES.txt into badline's data folder and opens it. \
             The release archives contain the same file; `badline licenses` prints it.",
            "",
        ) {
            self.actions.push(Action::OpenLicenses);
        }
        r.note(
            "badline may be used, copied, changed and passed on freely. The components \
             built into it (among them the OpenH264 video encoder by Cisco and the fonts \
             Press Start 2P and Departure Mono) come under their own open-source \
             licenses, whose notices travel with the program. The Commodore ROMs are \
             not part of badline.",
            th::text(),
        );
        r.section("LICENSE TEXTS PER KIND");
        for (name, n) in licenses::kinds() {
            r.note(&format!("{n:>4}  {name}"), th::text());
        }
    }

    fn feedback_store(&mut self) -> &mut crate::gui::feedback::Store {
        self.feedback
            .get_or_insert_with(|| crate::gui::feedback::Store::load(&crate::gui::feedback::dir()))
    }

    /// Tester feedback: topics, crash reports, the package.
    fn feedback_page(&mut self, r: &mut Rows, menu: &mut Menu, v: &View) {
        let checks: Vec<String> = v
            .checks
            .iter()
            .map(|c| {
                let mut s = format!("{:?} {}: {}", c.level, c.what, c.detail);
                if let Some(a) = c.advice {
                    s.push_str(&format!(" -> {a}"));
                }
                s
            })
            .collect();
        let program = v
            .status
            .program
            .clone()
            .or_else(|| {
                v.status.drives[0]
                    .media
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        let store = self.feedback_store();
        let topics = store.topics.clone();
        let crashes = store.crashes();
        r.section("YOUR TOPICS");
        let mut open = None;
        for (i, t) in topics.iter().enumerate() {
            let title = if t.title.is_empty() {
                "(no title yet)"
            } else {
                t.title.as_str()
            };
            if r.item(
                &format!("{}. {title}", i + 1),
                if t.picture { "with picture" } else { "" },
                "RETURN opens the topic.",
                false,
            ) == Act::Accept
            {
                open = Some(i);
            }
        }
        if r.action(
            "New topic",
            "Notes what you saw – with a picture of the C64 screen as it is now and the \
             program that runs.",
            "",
        ) {
            let id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            let store = self.feedback_store();
            let i = store.add(id, program);
            store.topics[i].picture = true;
            let path = store.picture_path(id);
            let _ = store.save();
            self.actions.push(Action::FeedbackPicture(path));
            open = Some(i);
        }
        if let Some(i) = open {
            menu.open(Sub::Topic(i));
        }
        if !crashes.is_empty() {
            r.section("CRASH REPORTS");
            r.info(
                "Crashes",
                &format!("{} – go into the package", crashes.len()),
            );
        }

        r.section("PACKAGE");
        let last = match &self.feedback_last {
            Some(Ok(p)) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            Some(Err(e)) => e.clone(),
            None => String::new(),
        };
        if r.action(
            "Make the package",
            "A ZIP in the screenshot folder: topics, pictures, crash reports and a \
             system report (no folder names). Nothing is sent – you send the file.",
            &last,
        ) {
            self.actions.push(Action::FeedbackPackage(checks));
        }
        if let Some(Ok(p)) = &self.feedback_last
            && r.action(
                "Show the package",
                "Shows it in the file manager. Without one, its path goes to the \
                 clipboard.",
                "",
            )
        {
            self.actions.push(Action::ShowFile(p.clone()));
        }
        if (!topics.is_empty() || !crashes.is_empty())
            && r.action(
                "Start over",
                "Removes all topics and crash reports (after you sent the package).",
                "",
            )
        {
            self.feedback_store().clear();
            self.feedback_last = None;
        }
    }

    /// One topic: title, what happened, what was expected, picture.
    fn topic_page(&mut self, r: &mut Rows, menu: &mut Menu, v: &View, i: usize) {
        let _ = v;
        let store = self.feedback_store();
        let Some(mut t) = store.topics.get(i).cloned() else {
            menu.close_sub();
            return;
        };
        let before = t.clone();
        r.section(&format!("TOPIC {}", i + 1));
        r.text(
            "Title",
            "A few words: what is it about?",
            &mut t.title,
            "(type)",
        );
        r.text(
            "What happened",
            "What you did and what badline did.",
            &mut t.happened,
            "(type)",
        );
        if t.happened.len() > 40 {
            r.note(&format!("  {}", t.happened), th::text());
        }
        r.text(
            "Expected",
            "What you expected instead (or how it looks on a real C64).",
            &mut t.expected,
            "(type)",
        );
        if t.expected.len() > 40 {
            r.note(&format!("  {}", t.expected), th::text());
        }
        r.text(
            "Program",
            "What ran (filled in when the topic was made).",
            &mut t.program,
            "(type)",
        );
        r.space();
        if r.action(
            "Take a new picture",
            "Replaces the topic's picture with the C64 screen as it is now.",
            if t.picture { "picture attached" } else { "" },
        ) {
            t.picture = true;
            let path = self.feedback_store().picture_path(t.id);
            self.actions.push(Action::FeedbackPicture(path));
        }
        if t.picture && r.action("Remove the picture", "", "") {
            t.picture = false;
            let _ = std::fs::remove_file(self.feedback_store().picture_path(t.id));
        }
        if r.action("Delete this topic", "", "") {
            let store = self.feedback_store();
            store.remove(i);
            let _ = store.save();
            menu.close_sub();
            return;
        }
        if t != before {
            let store = self.feedback_store();
            store.topics[i] = t;
            let _ = store.save();
        }
    }

    /// The first chord of a hotkey, for help texts ("its hotkey" when unbound).
    pub(super) fn chord(&self, cfg: &Config, h: Hot) -> String {
        cfg.hotkeys
            .chords(h)
            .first()
            .cloned()
            .unwrap_or_else(|| "(none)".into())
    }

    pub(super) fn config(&mut self) {
        self.actions.push(Action::Config);
    }
}

/// Menu name of a pad button (`padmap::BUTTONS` name).
fn pad_button_label(name: &str) -> &str {
    match name {
        "Up" => "D-pad up",
        "Down" => "D-pad down",
        "Left" => "D-pad left",
        "Right" => "D-pad right",
        "South" => "South (A)",
        "East" => "East (B)",
        "West" => "West (X)",
        "North" => "North (Y)",
        "L1" => "L1 / LB",
        "R1" => "R1 / RB",
        "L2" => "L2 / LT",
        "R2" => "R2 / RT",
        "Select" => "Select / Back",
        "Mode" => "Guide",
        "LeftThumb" => "Left stick click",
        "RightThumb" => "Right stick click",
        n => n,
    }
}
