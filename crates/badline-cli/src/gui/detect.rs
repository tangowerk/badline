//! Auto detection (#132): switches, the settings remembered per medium
//! (`media.toml` next to the config, keyed by `medium::Medium::fingerprint`) and the
//! decisions taken from the core probe's usage windows. Pure except `Store::load/save`.

use crate::medium::{Medium, Video};
use badline_core::c64::detect::Usage;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// MACHINE → "Auto detection": one switch for all plus one per detection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DetectConfig {
    pub on: bool,
    pub joystick: bool,
    pub video: bool,
    pub drive: bool,
    pub pots: bool,
    pub keyboard: bool,
    pub light_pen: bool,
}

impl Default for DetectConfig {
    fn default() -> Self {
        DetectConfig {
            on: true,
            joystick: true,
            video: true,
            drive: true,
            pots: true,
            keyboard: true,
            light_pen: true,
        }
    }
}

impl DetectConfig {
    fn wants(&self, p: Proposal) -> bool {
        self.on
            && match p {
                Proposal::TrueDrive => self.drive,
                Proposal::Pots(_) => self.pots,
                Proposal::Keyboard => self.keyboard,
                Proposal::LightPen => self.light_pen,
                Proposal::Video(_) => self.video,
            }
    }
}

/// What badline remembers about one medium.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Remembered {
    /// Name when it was last seen (for people reading the file).
    pub name: String,
    /// Control port (1 or 2) pad 1 drives.
    pub port: Option<u8>,
    /// The port was chosen by hand (detection no longer moves it).
    pub port_manual: bool,
    /// "pal" / "ntsc".
    pub video: Option<String>,
    /// Answers to proposals: `true` = accepted.
    pub true_drive: Option<bool>,
    /// POT devices: accepted with the port (1/2), or declined.
    pub pots: Option<bool>,
    pub pots_port: Option<u8>,
    pub keyboard: Option<bool>,
    pub light_pen: Option<bool>,
}

impl Remembered {
    pub fn video(&self) -> Option<Video> {
        match self.video.as_deref() {
            Some("pal") => Some(Video::Pal),
            Some("ntsc") => Some(Video::Ntsc),
            _ => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        Remembered {
            name: self.name.clone(),
            ..Default::default()
        } == *self
    }

    /// One line per remembered fact (MEDIA info card).
    pub fn lines(&self) -> Vec<String> {
        let yes = |b: bool| if b { "yes" } else { "no" };
        let mut v = Vec::new();
        if let Some(p) = self.port {
            v.push(format!(
                "Joystick in port {p}{}",
                if self.port_manual {
                    " (your choice)"
                } else {
                    ""
                }
            ));
        }
        if let Some(s) = &self.video {
            v.push(format!("Machine {}", s.to_ascii_uppercase()));
        }
        if let Some(b) = self.true_drive {
            v.push(format!("Real 1541: {}", yes(b)));
        }
        if let Some(b) = self.pots {
            match (b, self.pots_port) {
                (true, Some(p)) => v.push(format!("Paddles in port {p}")),
                _ => v.push(format!("Paddles: {}", yes(b))),
            }
        }
        if let Some(b) = self.light_pen {
            v.push(format!("Light pen: {}", yes(b)));
        }
        if let Some(b) = self.keyboard {
            v.push(format!(
                "Keyboard game hint: {}",
                if b { "seen" } else { "no" }
            ));
        }
        v
    }
}

/// All remembered media.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub media: BTreeMap<String, Remembered>,
}

impl Store {
    pub fn path() -> PathBuf {
        super::config::config_dir().join("media.toml")
    }

    pub fn load(path: &Path) -> Store {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        let s = toml::to_string(self).map_err(|e| e.to_string())?;
        std::fs::write(path, s).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// A suggestion the user answers with a key (accept / decline).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proposal {
    /// The virtual drive got drive code: switch drive 8 to a real 1541 and restart.
    TrueDrive,
    /// POT reads on this control port (0 = port 1): plug paddles in.
    Pots(usize),
    /// Own keyboard scan, no joystick: open the pad mapping to put keys on the pad.
    Keyboard,
    /// Light pen register reads: aim a light pen with the mouse.
    LightPen,
    /// The screen names the other video standard: restart as that machine.
    Video(Video),
}

impl Proposal {
    pub fn text(self) -> String {
        match self {
            Proposal::TrueDrive => {
                "the program sends code to the drive – restart with a real 1541?".into()
            }
            Proposal::Pots(p) => format!(
                "the program reads paddles or a mouse in port {} – plug paddles in?",
                p + 1
            ),
            Proposal::Keyboard => {
                "the program is played on the keyboard – put keys on the pad?".into()
            }
            Proposal::LightPen => "the program reads a light pen – aim one with the mouse?".into(),
            Proposal::Video(Video::Ntsc) => {
                "the program looks like an NTSC version – restart as an NTSC C64?".into()
            }
            Proposal::Video(Video::Pal) => {
                "the program looks like a PAL version – restart as a PAL C64?".into()
            }
        }
    }
}

/// What the session decided after looking at a usage window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Pad 1 to this port (0 = port 1).
    Port(usize),
    Propose(Proposal),
}

/// Detection for the medium that was opened last.
#[derive(Clone, Debug)]
pub struct Session {
    pub medium: Medium,
    pub mem: Remembered,
    /// Port pad 1 drives now because of this medium (detected or remembered).
    pub port: Option<usize>,
    /// Proposals already made in this run (asked once per run).
    asked: Vec<Proposal>,
    /// The proposal waiting for an answer and the frame it ends at.
    pub pending: Option<(Proposal, u64)>,
}

/// Frames a proposal waits for its answer.
pub const PROPOSAL_FRAMES: u64 = 15 * 50;

impl Session {
    pub fn new(medium: Medium, mem: Remembered) -> Session {
        let port = mem.port.map(|p| p as usize - 1);
        Session {
            medium,
            mem,
            port,
            asked: Vec::new(),
            pending: None,
        }
    }

    /// Video standard to start with: remembered, else the name's tag.
    pub fn video(&self) -> Option<Video> {
        self.mem.video().or(self.medium.video)
    }

    /// Ask `p` unless it was answered (remembered), asked in this run, switched off
    /// or another one is waiting.
    pub fn propose(&mut self, p: Proposal, cfg: &DetectConfig, frame: u64) -> Option<Event> {
        let answered = match p {
            Proposal::TrueDrive => self.mem.true_drive.is_some(),
            Proposal::Pots(_) => self.mem.pots.is_some(),
            Proposal::Keyboard => self.mem.keyboard.is_some(),
            Proposal::LightPen => self.mem.light_pen.is_some(),
            Proposal::Video(_) => self.mem.video.is_some(),
        };
        if answered || self.asked.contains(&p) || self.pending.is_some() || !cfg.wants(p) {
            return None;
        }
        self.asked.push(p);
        self.pending = Some((p, frame + PROPOSAL_FRAMES));
        Some(Event::Propose(p))
    }

    /// Decisions from one usage window. `pad_port` = where pad 1 is now (0 = port 1),
    /// `pots_free[p]` = nothing else uses port p's POT lines.
    pub fn window(
        &mut self,
        u: &Usage,
        cfg: &DetectConfig,
        pad_port: usize,
        pots_free: [bool; 2],
        pen_free: bool,
        frame: u64,
    ) -> Vec<Event> {
        let mut out = Vec::new();
        if !cfg.on {
            return out;
        }
        if cfg.joystick
            && !self.mem.port_manual
            && let Some(p) = u.joy_port()
            && p != pad_port
        {
            self.port = Some(p);
            self.mem.port = Some(p as u8 + 1);
            out.push(Event::Port(p));
        } else if cfg.joystick
            && !self.mem.port_manual
            && let Some(p) = u.joy_port()
        {
            // Already right: remember it all the same.
            self.mem.port = Some(p as u8 + 1);
        }
        if let Some(p) = u.pot_port()
            && pots_free[p]
            && let Some(e) = self.propose(Proposal::Pots(p), cfg, frame)
        {
            out.push(e);
        }
        if u.light_pen()
            && pen_free
            && let Some(e) = self.propose(Proposal::LightPen, cfg, frame)
        {
            out.push(e);
        }
        if u.keyboard_only()
            && let Some(e) = self.propose(Proposal::Keyboard, cfg, frame)
        {
            out.push(e);
        }
        out
    }

    /// The user's answer to the waiting proposal.
    pub fn answer(&mut self, p: Proposal, yes: bool) {
        if self.pending.is_some_and(|(q, _)| q == p) {
            self.pending = None;
        }
        match p {
            Proposal::TrueDrive => self.mem.true_drive = Some(yes),
            Proposal::Pots(port) => {
                self.mem.pots = Some(yes);
                self.mem.pots_port = yes.then_some(port as u8 + 1);
            }
            Proposal::Keyboard => self.mem.keyboard = Some(yes),
            Proposal::LightPen => self.mem.light_pen = Some(yes),
            Proposal::Video(v) => {
                if yes {
                    self.mem.video = Some(video_name(v).into());
                }
            }
        }
    }

    /// The port chosen by hand.
    pub fn manual_port(&mut self, p: usize) {
        self.port = Some(p);
        self.mem.port = Some(p as u8 + 1);
        self.mem.port_manual = true;
    }

    /// A waiting proposal that ran out of time (unanswered: asked again next run).
    pub fn expire(&mut self, frame: u64) -> bool {
        if self.pending.is_some_and(|(_, end)| frame >= end) {
            self.pending = None;
            return true;
        }
        false
    }
}

pub fn video_name(v: Video) -> &'static str {
    match v {
        Video::Pal => "pal",
        Video::Ntsc => "ntsc",
    }
}

/// The other standard's machine of the same generation (6569 ↔ 6567R8, 8565 ↔ 8562).
pub fn twin(m: badline_core::c64::vic::VicModel, v: Video) -> badline_core::c64::vic::VicModel {
    use badline_core::c64::vic::VicModel::*;
    match (v, m) {
        (Video::Ntsc, Mos8565) => Mos8562,
        (Video::Ntsc, m) if !m.is_ntsc() => Mos6567R8,
        (Video::Pal, Mos8562) => Mos8565,
        (Video::Pal, m) if m.is_ntsc() => Mos6569,
        (_, m) => m,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn medium() -> Medium {
        Medium {
            fingerprint: "0123456789abcdef".into(),
            name: "Game".into(),
            video: None,
        }
    }

    fn usage(joy: [u32; 2], keys: u32, pot: [u32; 2], pen: u32) -> Usage {
        Usage {
            frames: 16,
            joy,
            keys,
            pot,
            pen,
        }
    }

    #[test]
    fn joystick_moves_unless_chosen_by_hand() {
        let cfg = DetectConfig::default();
        let mut s = Session::new(medium(), Remembered::default());
        let e = s.window(&usage([10, 0], 0, [0, 0], 0), &cfg, 1, [true; 2], true, 0);
        assert_eq!(e, vec![Event::Port(0)]);
        assert_eq!(s.mem.port, Some(1));
        s.manual_port(1);
        let e = s.window(&usage([10, 0], 0, [0, 0], 0), &cfg, 1, [true; 2], true, 0);
        assert!(e.is_empty());
        assert_eq!(s.mem.port, Some(2));
        // Switched off: nothing moves.
        let mut s = Session::new(medium(), Remembered::default());
        let off = DetectConfig {
            joystick: false,
            ..Default::default()
        };
        assert!(
            s.window(&usage([10, 0], 0, [0, 0], 0), &off, 1, [true; 2], true, 0)
                .is_empty()
        );
    }

    #[test]
    fn proposals_once_and_remembered() {
        let cfg = DetectConfig::default();
        let mut s = Session::new(medium(), Remembered::default());
        let u = usage([0, 0], 0, [10, 0], 10);
        let e = s.window(&u, &cfg, 1, [true; 2], true, 0);
        // One at a time: the pen waits until the paddles are answered.
        assert_eq!(e, vec![Event::Propose(Proposal::Pots(0))]);
        s.answer(Proposal::Pots(0), true);
        assert_eq!((s.mem.pots, s.mem.pots_port), (Some(true), Some(1)));
        let e = s.window(&u, &cfg, 1, [true; 2], true, 100);
        assert_eq!(e, vec![Event::Propose(Proposal::LightPen)]);
        // Unanswered: expires, not asked again in this run.
        assert!(s.expire(100 + PROPOSAL_FRAMES));
        assert!(s.window(&u, &cfg, 1, [true; 2], true, 2000).is_empty());
        assert_eq!(s.mem.light_pen, None);
        // Next run: the remembered paddle answer is not asked again, the pen is.
        let mut t = Session::new(medium(), s.mem.clone());
        let e = t.window(&u, &cfg, 1, [true; 2], true, 0);
        assert_eq!(e, vec![Event::Propose(Proposal::LightPen)]);
    }

    #[test]
    fn keyboard_game() {
        let cfg = DetectConfig::default();
        let mut s = Session::new(medium(), Remembered::default());
        let e = s.window(&usage([0, 0], 10, [0, 0], 0), &cfg, 1, [true; 2], true, 0);
        assert_eq!(e, vec![Event::Propose(Proposal::Keyboard)]);
    }

    #[test]
    fn twins() {
        use badline_core::c64::vic::VicModel::*;
        assert_eq!(twin(Mos6569, Video::Ntsc), Mos6567R8);
        assert_eq!(twin(Mos8565, Video::Ntsc), Mos8562);
        assert_eq!(twin(Mos6567R56A, Video::Pal), Mos6569);
        assert_eq!(twin(Mos8562, Video::Pal), Mos8565);
        assert_eq!(twin(Mos6569, Video::Pal), Mos6569);
    }

    #[test]
    fn store_round_trip() {
        let mut st = Store::default();
        st.media.insert(
            "0123456789abcdef".into(),
            Remembered {
                name: "Game".into(),
                port: Some(1),
                video: Some("ntsc".into()),
                ..Default::default()
            },
        );
        let s = toml::to_string(&st).unwrap();
        assert_eq!(toml::from_str::<Store>(&s).unwrap(), st);
        assert!(Remembered::default().is_empty());
    }
}
