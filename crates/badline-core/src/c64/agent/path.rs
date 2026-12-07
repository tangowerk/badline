//! The player's way through a game (#109 follow-up): per frame the *place* (an
//! expression the coach picks – stage, scroll position, …) and the player's joystick.
//! A rule with the action `follow` replays it by place, not by time: wherever the
//! machine is, it presses what the player pressed at that place.
//!
//! [`Follower`]: on entering a place it goes to the player's *last* visit of that
//! place (after a lost life the player usually got through on a later try, and
//! stretches appended later – [`Path::append`], found by a search – win the same
//! way); when that last visit lies in the stretch it is playing anyway, it goes on to
//! the next visit ahead in time instead (a stretch is played forward); while the place stays the same it plays that visit's steps in time (how long
//! the player held up for a jump, waited for an enemy). Staying longer than the player
//! keeps the last step pressed. A place the player never was at continues the steps
//! in time, like a person replaying from memory, up to the end of the stretch it is in
//! (stretches: the player's tries between lost lives, each appended search result);
//! past that end the follower does not fire and the rules below it play until it
//! reaches a known place again. Only a follower that has not played yet starts at the
//! nearest place the player was at; a rule's condition keeps it off screens where the
//! place means nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::super::C64;
use super::super::debug::Cond;
use super::study::{Study, joy_text};

/// How far ahead in its stretch a follower looks for the next visit of a place.
const AHEAD: usize = 2000;

/// A recorded way: one step per frame.
#[derive(Clone, Debug)]
pub struct Path {
    /// What "place" means in this game.
    pub place: Cond,
    /// Joystick port the steps are for (0 = port 1, 1 = port 2).
    pub port: usize,
    /// `(place, joystick bits)` per frame.
    steps: Vec<(i64, u8)>,
    /// Place → start of its last run in `steps`.
    last: BTreeMap<i64, usize>,
    /// Indices where a new stretch starts (never played into from the step before).
    breaks: BTreeSet<usize>,
}

/// How to cut a path out of a studied session.
#[derive(Clone, Debug, Default)]
pub struct PathSpec {
    /// Only frames where this holds (in the game, not on the title screen).
    pub during: Option<Cond>,
    /// Lives (or energy): when it falls, the frames just before are dropped.
    pub lives: Option<Cond>,
    /// Frames dropped before each fall of `lives`.
    pub cut: usize,
    /// Frame range of the study (end exclusive).
    pub from: usize,
    pub to: Option<usize>,
}

impl Path {
    /// The player's frames of a studied session (agent frames are skipped).
    pub fn from_study(st: &Study, place: Cond, port: usize, spec: &PathSpec) -> Path {
        let mut steps: Vec<(i64, u8)> = Vec::new();
        let mut breaks = BTreeSet::new();
        let to = spec.to.unwrap_or(usize::MAX).min(st.frames().len());
        let mut last_lives = None;
        // A gap (agent frames, frames outside `during`) also starts a new stretch.
        let mut gap = false;
        st.walk_ram(|i, ram, fr| {
            if i < spec.from || i >= to {
                return;
            }
            if let Some(l) = &spec.lives {
                let v = l.value_ram(ram);
                if last_lives.is_some_and(|o| v < o) {
                    let keep = steps.len().saturating_sub(spec.cut);
                    steps.truncate(keep);
                    breaks.retain(|&b| b < keep);
                    gap = true;
                }
                last_lives = Some(v);
            }
            if fr.agent || spec.during.as_ref().is_some_and(|c| c.value_ram(ram) == 0) {
                gap = true;
                return;
            }
            if gap && !steps.is_empty() {
                breaks.insert(steps.len());
            }
            gap = false;
            steps.push((place.value_ram(ram), fr.held[port] & 0x1F));
        });
        let mut p = Path::new(place, port, steps);
        p.breaks = breaks;
        p.index();
        p
    }

    pub fn new(place: Cond, port: usize, steps: Vec<(i64, u8)>) -> Path {
        let mut p = Path {
            place,
            port,
            steps,
            last: BTreeMap::new(),
            breaks: BTreeSet::new(),
        };
        p.index();
        p
    }

    fn index(&mut self) {
        self.last.clear();
        for (i, s) in self.steps.iter().enumerate() {
            if i == 0 || self.steps[i - 1].0 != s.0 || self.breaks.contains(&i) {
                self.last.insert(s.0, i);
            }
        }
    }

    /// A stretch to play from now on at its places (a later visit wins).
    pub fn append(&mut self, steps: &[(i64, u8)]) {
        if steps.is_empty() {
            return;
        }
        if !self.steps.is_empty() {
            self.breaks.insert(self.steps.len());
        }
        self.steps.extend_from_slice(steps);
        self.index();
    }

    /// Where stretches start (after the first).
    pub fn breaks(&self) -> impl Iterator<Item = usize> + '_ {
        self.breaks.iter().copied()
    }

    /// Start of the last run at `place`, or of the nearest place's last run (ties
    /// go to the higher place).
    fn lookup(&self, place: i64) -> Option<usize> {
        let below = self.last.range(..=place).next_back();
        let above = self.last.range(place..).next();
        match (below, above) {
            (Some((&b, &i)), Some((&a, &j))) => Some(if place.abs_diff(b) < a.abs_diff(place) {
                i
            } else {
                j
            }),
            (Some((_, &i)), None) | (None, Some((_, &i))) => Some(i),
            (None, None) => None,
        }
    }

    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn steps(&self) -> &[(i64, u8)] {
        &self.steps
    }

    /// Distinct places, lowest and highest.
    pub fn places(&self) -> (usize, i64, i64) {
        let mut v: Vec<i64> = self.steps.iter().map(|s| s.0).collect();
        v.sort_unstable();
        v.dedup();
        (
            v.len(),
            v.first().copied().unwrap_or(0),
            v.last().copied().unwrap_or(0),
        )
    }

    /// Text form (kept in the agent's memory): `place <expr>`, `port <n>`, then runs
    /// `<place>:<joy hex>*<frames>` separated by spaces; `|` starts a new stretch.
    pub fn to_text(&self) -> String {
        let mut out = format!("place {}\nport {}\n", self.place.text, self.port + 1);
        let mut runs: Vec<String> = Vec::new();
        let mut i = 0;
        while i < self.steps.len() {
            if self.breaks.contains(&i) {
                runs.push("|".into());
            }
            let s = self.steps[i];
            let mut n = 1;
            while i + n < self.steps.len()
                && self.steps[i + n] == s
                && !self.breaks.contains(&(i + n))
            {
                n += 1;
            }
            runs.push(if n == 1 {
                format!("{}:{:x}", s.0, s.1)
            } else {
                format!("{}:{:x}*{n}", s.0, s.1)
            });
            i += n;
        }
        for line in runs.chunks(16) {
            out.push_str(&line.join(" "));
            out.push('\n');
        }
        out
    }

    pub fn parse(text: &str) -> Result<Path, String> {
        let mut place = None;
        let mut port = 1;
        let mut steps = Vec::new();
        let mut breaks = BTreeSet::new();
        for line in text.lines() {
            let t = line.trim();
            if let Some(e) = t.strip_prefix("place ") {
                place = Some(Cond::parse(e)?);
            } else if let Some(p) = t.strip_prefix("port ") {
                port = match p.trim() {
                    "1" => 0,
                    "2" => 1,
                    p => return Err(format!("path: bad port '{p}'")),
                };
            } else {
                for run in t.split_whitespace() {
                    if run == "|" {
                        breaks.insert(steps.len());
                        continue;
                    }
                    let bad = || format!("path: bad step '{run}'");
                    let (pl, rest) = run.split_once(':').ok_or_else(bad)?;
                    let (joy, n) = rest.split_once('*').unwrap_or((rest, "1"));
                    let pl: i64 = pl.parse().map_err(|_| bad())?;
                    let joy = u8::from_str_radix(joy, 16).map_err(|_| bad())?;
                    let n: usize = n.parse().map_err(|_| bad())?;
                    steps.extend(std::iter::repeat_n((pl, joy & 0x1F), n));
                }
            }
        }
        let mut p = Path::new(
            place.ok_or("path: missing 'place <expr>' line")?,
            port,
            steps,
        );
        p.breaks = breaks;
        p.index();
        Ok(p)
    }

    /// One line per stretch of the path with the same input, for the coach:
    /// `place a..b: right+up (n frames)`, at most `max` lines.
    pub fn summary(&self, max: usize) -> Vec<String> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.steps.len() && out.len() < max {
            let (p0, j) = self.steps[i];
            let mut n = 1;
            while i + n < self.steps.len() && self.steps[i + n].1 == j {
                n += 1;
            }
            let p1 = self.steps[i + n - 1].0;
            out.push(format!(
                "  step {i}: place {p0}..{p1}: {} ({n} frames)",
                joy_text(j)
            ));
            i += n;
        }
        out
    }
}

/// Plays a [`Path`] by place (state of a `follow` rule, copied with the machine).
#[derive(Clone, Debug, Default)]
pub struct Follower {
    pub path: Option<Arc<Path>>,
    cursor: usize,
    /// Place of the last frame.
    at: Option<i64>,
}

impl Follower {
    pub fn new(path: Option<Arc<Path>>) -> Follower {
        Follower {
            path,
            cursor: 0,
            at: None,
        }
    }

    /// The step to press this frame: `(port, joystick bits)`; `None` only for an
    /// empty path.
    pub fn next(&mut self, c64: &C64) -> Option<(usize, u8)> {
        let path = self.path.as_ref()?;
        let place = path.place.value(c64);
        let steps = &path.steps;
        let here = |i: usize| steps.get(i).is_some_and(|s| s.0 == place);
        // The next step in time; none past the end of a stretch.
        let onward = |c: usize| (c < steps.len() && !path.breaks.contains(&c)).then_some(c);
        // Entering a known place: its last visit; in the stretch being played, the
        // next visit ahead.
        let stretch = |i: usize| path.breaks.range(..=i).next_back().copied().unwrap_or(0);
        let known = path.last.get(&place).map(|&last| {
            let played = self.cursor.saturating_sub(1);
            if stretch(last) != stretch(played) {
                return last;
            }
            let end = path
                .breaks
                .range(played + 1..)
                .next()
                .copied()
                .unwrap_or(steps.len());
            (self.cursor..end.min(self.cursor + AHEAD))
                .find(|&j| {
                    steps[j].0 == place
                        && (j == 0 || steps[j - 1].0 != place || path.breaks.contains(&j))
                })
                .unwrap_or(last)
        });
        let prev = self.at.replace(place);
        let i = if prev.is_none() {
            path.lookup(place)?
        } else if prev != Some(place) {
            match known {
                Some(k) => k,
                None => onward(self.cursor)?,
            }
        } else if here(self.cursor) && !path.breaks.contains(&self.cursor) {
            self.cursor
        } else if self.cursor > 0 && here(self.cursor - 1) {
            // Longer here than the player: keep pressing the last step.
            self.cursor - 1
        } else {
            onward(self.cursor)?
        };
        self.cursor = i + 1;
        Some((path.port, steps[i].1))
    }

    /// Where the follower is in the path (for the panel / coach).
    pub fn cursor(&self) -> usize {
        self.cursor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretches_survive_the_text_form() {
        let mut p = Path::new(
            Cond::parse("[$02]").unwrap(),
            1,
            vec![(1, 8), (1, 8), (2, 9)],
        );
        p.append(&[(2, 1), (3, 1)]);
        assert_eq!(p.breaks().collect::<Vec<_>>(), [3]);
        // The appended stretch wins place 2, its runs are not joined with the old.
        assert_eq!(p.last.get(&2), Some(&3));
        let t = p.to_text();
        assert!(t.contains("2:9 | 2:1"), "{t}");
        let q = Path::parse(&t).unwrap();
        assert_eq!(q.steps(), p.steps());
        assert_eq!(q.breaks().collect::<Vec<_>>(), [3]);
        assert_eq!(q.last, p.last);
    }
}
