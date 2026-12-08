//! Jukebox (#43, M48 S2): what plays next. A queue of tunes, the position in it,
//! shuffle and repeat; when the playing song has run its length (song length
//! database, else a default), the next one is asked for. Pure – the UI sends the
//! answers to the emulation thread as `Cmd::PlayTune`.

use std::path::PathBuf;

use super::emu::TuneStatus;

/// One queue entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub path: PathBuf,
    /// 1-based; 0 = the file's start song.
    pub song: u16,
    pub title: String,
    /// Length per song (ms) from the song length database (empty = unknown).
    pub lengths: Vec<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    #[default]
    Off,
    /// The queue starts over at its end.
    All,
    /// The song starts again.
    One,
}

impl Repeat {
    pub const ALL: [Repeat; 3] = [Repeat::Off, Repeat::All, Repeat::One];

    pub fn label(self) -> &'static str {
        match self {
            Repeat::Off => "off",
            Repeat::All => "list",
            Repeat::One => "song",
        }
    }

    pub fn from_label(s: &str) -> Repeat {
        Repeat::ALL
            .into_iter()
            .find(|r| r.label() == s)
            .unwrap_or_default()
    }
}

/// What to play: a file and a song (1-based, 0 = start song).
pub type Play = (PathBuf, u16);

#[derive(Debug)]
pub struct Jukebox {
    pub queue: Vec<Item>,
    /// Index into `order` of the entry playing.
    pos: Option<usize>,
    /// Play order (indices into `queue`): in sequence or shuffled.
    order: Vec<usize>,
    pub shuffle: bool,
    pub repeat: Repeat,
    /// Length for songs the database does not know (ms; 0 = until skipped).
    pub default_ms: u32,
    /// The jukebox is in charge: the machine plays what it asked for. Opening
    /// anything else hands control back.
    active: bool,
    /// What was asked for last, until the status shows it playing.
    asked: Option<Play>,
    rng: u64,
}

impl Default for Jukebox {
    fn default() -> Jukebox {
        Jukebox {
            queue: Vec::new(),
            pos: None,
            order: Vec::new(),
            shuffle: false,
            repeat: Repeat::Off,
            default_ms: 180_000,
            active: false,
            asked: None,
            rng: 0x9E37_79B9_7F4A_7C15,
        }
    }
}

impl Jukebox {
    /// Seed for shuffling (the UI passes the time; tests a constant).
    pub fn seed(&mut self, s: u64) {
        self.rng = s | 1;
    }

    fn rand(&mut self, n: usize) -> usize {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n.max(1)
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// The queue entry playing (or last played).
    pub fn current(&self) -> Option<&Item> {
        self.queue.get(*self.order.get(self.pos?)?)
    }

    /// Index into `queue` of the entry playing.
    pub fn current_index(&self) -> Option<usize> {
        self.order.get(self.pos?).copied()
    }

    /// Play order: in sequence, or shuffled with `first` at the front.
    fn reorder(&mut self, first: Option<usize>) {
        self.order = (0..self.queue.len()).collect();
        if self.shuffle {
            for i in (1..self.order.len()).rev() {
                let j = self.rand(i + 1);
                self.order.swap(i, j);
            }
            if let Some(f) = first
                && let Some(k) = self.order.iter().position(|&o| o == f)
            {
                self.order.remove(k);
                self.order.insert(0, f);
            }
        }
    }

    /// Replace the queue and play entry `start` of it.
    pub fn play_queue(&mut self, items: Vec<Item>, start: usize) -> Option<Play> {
        self.queue = items;
        if self.queue.is_empty() {
            self.pos = None;
            return None;
        }
        let start = start.min(self.queue.len() - 1);
        self.reorder(Some(start));
        self.pos = self.order.iter().position(|&o| o == start);
        self.ask()
    }

    /// Switch shuffle; the entry playing stays, the rest is reordered.
    pub fn set_shuffle(&mut self, on: bool) {
        if self.shuffle == on {
            return;
        }
        self.shuffle = on;
        let cur = self.current_index();
        self.reorder(cur);
        self.pos = cur.and_then(|c| self.order.iter().position(|&o| o == c));
    }

    /// Add entries at the end (in shuffle mode at random places after the one
    /// playing).
    pub fn append(&mut self, items: Vec<Item>) {
        for it in items {
            let i = self.queue.len();
            self.queue.push(it);
            let at = match (self.shuffle, self.pos) {
                (true, Some(p)) => p + 1 + self.rand(self.order.len() - p),
                _ => self.order.len(),
            };
            self.order.insert(at.min(self.order.len()), i);
        }
    }

    /// Remove queue entry `i`.
    pub fn remove(&mut self, i: usize) {
        if i >= self.queue.len() {
            return;
        }
        let cur = self.current_index();
        self.queue.remove(i);
        self.order.retain(|&o| o != i);
        for o in &mut self.order {
            if *o > i {
                *o -= 1;
            }
        }
        self.pos = match cur {
            Some(c) if c == i => None,
            Some(c) => {
                let c = if c > i { c - 1 } else { c };
                self.order.iter().position(|&o| o == c)
            }
            None => None,
        };
    }

    fn ask(&mut self) -> Option<Play> {
        let it = self.current()?;
        let p = (it.path.clone(), it.song);
        self.active = true;
        self.asked = Some(p.clone());
        Some(p)
    }

    /// The next entry (repeat list wraps; at the end without it the jukebox stops).
    pub fn next_entry(&mut self) -> Option<Play> {
        let p = self.pos.map_or(0, |p| p + 1);
        if p >= self.order.len() {
            if self.repeat != Repeat::All || self.order.is_empty() {
                self.active = false;
                return None;
            }
            if self.shuffle {
                self.reorder(None);
            }
            self.pos = Some(0);
        } else {
            self.pos = Some(p);
        }
        self.ask()
    }

    /// The previous entry (wraps with repeat list).
    pub fn prev(&mut self) -> Option<Play> {
        let n = self.order.len();
        if n == 0 {
            return None;
        }
        self.pos = Some(match self.pos {
            Some(0) | None if self.repeat == Repeat::All => n - 1,
            Some(0) | None => 0,
            Some(p) => p - 1,
        });
        self.ask()
    }

    /// Another song of the tune playing (the queue position stays).
    pub fn song(&mut self, st: &TuneStatus, song: u16) -> Option<Play> {
        let song = song.clamp(1, st.songs.max(1));
        self.active = self.current().is_some_and(|c| c.path == st.path);
        let p = (st.path.clone(), song);
        self.asked = self.active.then(|| p.clone());
        Some(p)
    }

    /// Stop being in charge (the user opened something else, or pressed stop).
    pub fn stop(&mut self) {
        self.active = false;
        self.asked = None;
    }

    /// Length of the song playing (ms), `None` = plays until skipped.
    pub fn length(&self, st: &TuneStatus) -> Option<u32> {
        let known = self
            .current()
            .filter(|c| c.path == st.path)
            .and_then(|c| c.lengths.get(st.song.checked_sub(1)? as usize).copied());
        known.or((self.default_ms > 0).then_some(self.default_ms))
    }

    /// Called every frame with the machine's tune: when the song has run its
    /// length, what to play next.
    pub fn tick(&mut self, st: Option<&TuneStatus>) -> Option<Play> {
        if !self.active {
            return None;
        }
        // Waiting for the machine to start what was asked for.
        if let Some((path, song)) = &self.asked {
            match st {
                Some(t) if &t.path == path && (*song == 0 || t.song == *song) => {
                    t.elapsed_ms?;
                    self.asked = None;
                }
                _ => return None,
            }
        }
        let Some(t) = st else {
            // Something else runs now.
            self.active = false;
            return None;
        };
        if self.current().is_none_or(|c| c.path != t.path) {
            self.active = false;
            return None;
        }
        let (Some(el), Some(len)) = (t.elapsed_ms, self.length(t)) else {
            return None;
        };
        if el < len as u64 {
            return None;
        }
        if self.repeat == Repeat::One {
            let p = (t.path.clone(), t.song);
            self.asked = Some(p.clone());
            return Some(p);
        }
        self.next_entry()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(n: usize, len: u32) -> Item {
        Item {
            path: PathBuf::from(format!("/t/{n}.sid")),
            song: 0,
            title: format!("t{n}"),
            lengths: vec![len, 5_000],
        }
    }

    fn status(p: &Play, song: u16, el: Option<u64>) -> TuneStatus {
        TuneStatus {
            path: p.0.clone(),
            song,
            songs: 2,
            elapsed_ms: el,
            ..Default::default()
        }
    }

    #[test]
    fn songs_advance_after_their_length() {
        let mut j = Jukebox::default();
        let p = j
            .play_queue((0..3).map(|n| item(n, 10_000)).collect(), 1)
            .unwrap();
        assert_eq!(p.0, PathBuf::from("/t/1.sid"));
        // Still starting, then playing.
        assert_eq!(j.tick(Some(&status(&p, 1, None))), None);
        assert_eq!(j.tick(Some(&status(&p, 1, Some(9_999)))), None);
        let p = j.tick(Some(&status(&p, 1, Some(10_000)))).unwrap();
        assert_eq!(p.0, PathBuf::from("/t/2.sid"));
        // The old tune's status until the new one shows: no double step.
        assert_eq!(
            j.tick(Some(&status(
                &(PathBuf::from("/t/1.sid"), 0),
                1,
                Some(10_100)
            ))),
            None
        );
        // Sub-tune 2 has its own length.
        assert_eq!(j.tick(Some(&status(&p, 2, Some(1)))), None);
        assert!(j.tick(Some(&status(&p, 2, Some(5_000)))).is_none());
        assert!(!j.active(), "end of the list without repeat");
    }

    #[test]
    fn repeat_wraps_or_repeats_the_song() {
        let mut j = Jukebox {
            repeat: Repeat::All,
            ..Default::default()
        };
        let p = j
            .play_queue(vec![item(0, 1_000), item(1, 1_000)], 1)
            .unwrap();
        j.tick(Some(&status(&p, 1, Some(0))));
        let p = j.tick(Some(&status(&p, 1, Some(1_000)))).unwrap();
        assert_eq!(p.0, PathBuf::from("/t/0.sid"));
        assert_eq!(j.prev().unwrap().0, PathBuf::from("/t/1.sid"));
        j.repeat = Repeat::One;
        let st = status(&(PathBuf::from("/t/1.sid"), 0), 1, Some(0));
        j.tick(Some(&st));
        let again = j.tick(Some(&status(&st.path.clone().into_play(), 1, Some(1_000))));
        assert_eq!(again, Some((PathBuf::from("/t/1.sid"), 1)));
    }

    trait IntoPlay {
        fn into_play(self) -> Play;
    }
    impl IntoPlay for PathBuf {
        fn into_play(self) -> Play {
            (self, 0)
        }
    }

    #[test]
    fn unknown_lengths_use_the_default_and_others_take_over() {
        let mut j = Jukebox {
            default_ms: 2_000,
            ..Default::default()
        };
        let mut it = item(0, 0);
        it.lengths.clear();
        let p = j.play_queue(vec![it, item(1, 9_000)], 0).unwrap();
        j.tick(Some(&status(&p, 1, Some(0))));
        assert!(j.tick(Some(&status(&p, 1, Some(2_000)))).is_some());
        // The user opened another file: the jukebox lets go.
        let other = status(&(PathBuf::from("/x.sid"), 0), 1, Some(0));
        let mut k = Jukebox::default();
        let p = k.play_queue(vec![item(0, 1_000)], 0).unwrap();
        k.tick(Some(&status(&p, 1, Some(0))));
        assert_eq!(k.tick(Some(&other)), None);
        assert!(!k.active());
        // default 0 = until skipped.
        let mut z = Jukebox {
            default_ms: 0,
            ..Default::default()
        };
        let mut it = item(0, 0);
        it.lengths.clear();
        let p = z.play_queue(vec![it, item(1, 1)], 0).unwrap();
        z.tick(Some(&status(&p, 1, Some(0))));
        assert_eq!(z.tick(Some(&status(&p, 1, Some(10_000_000)))), None);
    }

    #[test]
    fn shuffle_plays_everything_once_and_keeps_the_current() {
        let mut j = Jukebox::default();
        j.seed(42);
        j.shuffle = true;
        let first = j
            .play_queue((0..20).map(|n| item(n, 1)).collect(), 7)
            .unwrap();
        assert_eq!(first.0, PathBuf::from("/t/7.sid"));
        let mut seen = vec![first.0];
        while let Some(p) = j.next_entry() {
            seen.push(p.0);
        }
        assert_eq!(seen.len(), 20);
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 20);
        assert_ne!(
            j.order,
            (0..20).collect::<Vec<_>>(),
            "shuffled, not in sequence"
        );
        // Switching shuffle off keeps the entry playing.
        let mut k = Jukebox::default();
        k.seed(1);
        k.set_shuffle(true);
        k.play_queue((0..5).map(|n| item(n, 1)).collect(), 3);
        k.set_shuffle(false);
        assert_eq!(k.current_index(), Some(3));
        assert_eq!(k.next_entry().unwrap().0, PathBuf::from("/t/4.sid"));
    }

    #[test]
    fn remove_and_append_keep_the_position() {
        let mut j = Jukebox::default();
        j.play_queue((0..4).map(|n| item(n, 1)).collect(), 2);
        j.remove(0);
        assert_eq!(j.current().unwrap().title, "t2");
        j.append(vec![item(9, 1)]);
        assert_eq!(j.next_entry().unwrap().0, PathBuf::from("/t/3.sid"));
        assert_eq!(j.next_entry().unwrap().0, PathBuf::from("/t/9.sid"));
        j.remove(j.current_index().unwrap());
        assert!(j.current().is_none());
    }
}
