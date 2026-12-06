//! Easter eggs (#146): small jokes about Commodore and the 80s, shown as an OSD
//! notice. Pure logic – the app feeds it keys, power cycles, degausses and the
//! READY prompt and shows what comes back; nothing here touches the emulation.
//! Off with SYSTEM → "Easter eggs" (config `ui.easter_eggs`).

use std::collections::VecDeque;

/// Keys the eggs listen to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    B,
    A,
    Other,
}

const KONAMI: [Key; 10] = [
    Key::Up,
    Key::Up,
    Key::Down,
    Key::Down,
    Key::Left,
    Key::Right,
    Key::Left,
    Key::Right,
    Key::B,
    Key::A,
];

/// Power cycles within this many seconds …
const POWER_WINDOW: f64 = 20.0;
const POWER_COUNT: usize = 5;
const DEGAUSS_WINDOW: f64 = 6.0;
const DEGAUSS_COUNT: usize = 3;
/// Seconds at the READY prompt without anything happening.
const PROMPT_IDLE: f64 = 600.0;

#[derive(Default)]
pub struct Eggs {
    konami: usize,
    power: VecDeque<f64>,
    degauss: VecDeque<f64>,
    prompt_since: Option<f64>,
    prompt_told: bool,
}

/// `times` gets `now`; true once `count` of them fall within `window` seconds (then
/// it starts over, so the joke needs another round).
fn burst(times: &mut VecDeque<f64>, now: f64, window: f64, count: usize) -> bool {
    times.push_back(now);
    while times.front().is_some_and(|&t| now - t > window) {
        times.pop_front();
    }
    if times.len() >= count {
        times.clear();
        return true;
    }
    false
}

impl Eggs {
    /// A key press (any key; the code ignores what it does not know).
    pub fn key(&mut self, k: Key) -> Option<&'static str> {
        if k == KONAMI[self.konami] {
            self.konami += 1;
        } else {
            // A wrong key may still be the start of the code (↑ ↑ ↑ …).
            self.konami =
                usize::from(k == KONAMI[0]) + usize::from(self.konami == 2 && k == Key::Up);
        }
        if self.konami == KONAMI.len() {
            self.konami = 0;
            return Some(
                "↑↑↓↓←→←→BA – 30 extra lives? Wrong console. Real cheats live in the inspector (Alt+I).",
            );
        }
        None
    }

    pub fn power_cycle(&mut self, now: f64) -> Option<&'static str> {
        burst(&mut self.power, now, POWER_WINDOW, POWER_COUNT)
            .then_some("Have you tried turning it off and on again? – Oh. You have. Five times.")
    }

    pub fn degauss(&mut self, now: f64) -> Option<&'static str> {
        burst(&mut self.degauss, now, DEGAUSS_WINDOW, DEGAUSS_COUNT)
            .then_some("BZZOINNG. The neighbours' TV just turned green.")
    }

    /// Called regularly: whether the C64 sits at the READY prompt (cursor blinking,
    /// nothing typed). Once per stay after ten minutes.
    pub fn prompt(&mut self, at_prompt: bool, now: f64) -> Option<&'static str> {
        if !at_prompt {
            self.prompt_since = None;
            self.prompt_told = false;
            return None;
        }
        let since = *self.prompt_since.get_or_insert(now);
        if !self.prompt_told && now - since >= PROMPT_IDLE {
            self.prompt_told = true;
            return Some("READY. – Still ready. It has been ready since 1982.");
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn konami_code_needs_the_whole_sequence() {
        let mut e = Eggs::default();
        let mut feed = |keys: &[Key]| keys.iter().filter_map(|&k| e.key(k)).count();
        assert_eq!(feed(&KONAMI), 1);
        assert_eq!(feed(&KONAMI[..9]), 0);
        assert_eq!(feed(&[Key::Other]), 0);
        // Restarted, then complete with an extra ↑ in front.
        assert_eq!(feed(&[Key::Up]), 0);
        assert_eq!(feed(&KONAMI), 1);
        assert_eq!(feed(&[Key::Up, Key::Down]), 0);
        assert_eq!(feed(&KONAMI[2..]), 0);
    }

    #[test]
    fn bursts_and_prompt_idle() {
        let mut e = Eggs::default();
        let hits: usize = [0.0, 3.0, 6.0, 9.0, 12.0]
            .iter()
            .filter_map(|&t| e.power_cycle(t))
            .count();
        assert_eq!(hits, 1);
        // Spread out: never.
        assert!(
            [0.0, 30.0, 60.0, 90.0, 120.0]
                .iter()
                .all(|&t| e.power_cycle(t + 100.0).is_none())
        );
        assert!(e.degauss(0.0).is_none() && e.degauss(1.0).is_none());
        assert!(e.degauss(2.0).is_some());
        assert!(e.prompt(true, 0.0).is_none());
        assert!(e.prompt(true, 599.0).is_none());
        assert!(e.prompt(true, 600.0).is_some());
        assert!(e.prompt(true, 1300.0).is_none(), "once per stay");
        assert!(e.prompt(false, 1301.0).is_none());
        assert!(e.prompt(true, 1302.0).is_none());
        assert!(e.prompt(true, 1902.0).is_some());
    }
}
