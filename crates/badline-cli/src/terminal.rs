//! badline terminal (#78): own PETSCII terminal for the SwiftLink with a phone
//! book (`assets/terminal/terminal.asm`). The phone book is the last part of the
//! PRG – [`prg`] replaces it with the user's entries.

use crate::modem_net::Entry;

/// The assembled terminal with its default phone book.
pub const PRG: &[u8] = include_bytes!("../assets/terminal/terminal.prg");

/// Most entries the terminal shows.
pub const MAX_ENTRIES: usize = 20;

/// The terminal with `book` as its phone book (entries without host skipped,
/// names cut to 30 and hosts to 60 characters, non-ASCII as `?`).
pub fn prg(book: &[Entry]) -> Vec<u8> {
    let load = u16::from_le_bytes([PRG[0], PRG[1]]) as usize;
    // $0810 JMP start, $0813 address of the phone book.
    let at = 0x0813 - load + 2;
    let addr = u16::from_le_bytes([PRG[at], PRG[at + 1]]) as usize;
    let mut out = PRG[..addr - load + 2].to_vec();
    let entries: Vec<&Entry> = book
        .iter()
        .filter(|e| !e.host.trim().is_empty())
        .take(MAX_ENTRIES)
        .collect();
    out.push(entries.len() as u8);
    let ascii = |s: &str, n: usize, out: &mut Vec<u8>| {
        out.extend(s.trim().chars().take(n).map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c as u8
            } else {
                b'?'
            }
        }));
        out.push(0);
    };
    for e in entries {
        let name = if e.name.trim().is_empty() {
            &e.host
        } else {
            &e.name
        };
        ascii(name, 30, &mut out);
        ascii(&e.host, 60, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use badline_core::c64::C64;
    use badline_core::c64::input::key_by_name;
    use badline_core::c64::modem::{Interface, ModemEvent};
    use badline_core::machine::Machine;

    fn entry(name: &str, host: &str) -> Entry {
        Entry {
            name: name.into(),
            host: host.into(),
            number: String::new(),
        }
    }

    #[test]
    fn phone_book_replaces_the_default() {
        let p = prg(&[entry("Böse BBS", "evil.example:6400"), entry("x", " ")]);
        assert!(p.len() < PRG.len());
        assert!(p.ends_with(b"\x01B?se BBS\0evil.example:6400\0"));
    }

    fn tap(m: &mut C64, key: &str) {
        let k = key_by_name(key).unwrap();
        m.bus.input.set_key(k, true);
        m.run_cycles(60_000);
        m.bus.input.set_key(k, false);
        m.run_cycles(60_000);
    }

    /// Dial from the phone book, show a BBS screen, keep up with a fast stream
    /// (RTS flow control), hang up with F1.
    #[test]
    fn dials_shows_and_hangs_up() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms");
        let Ok(roms) = crate::roms::load(&dir) else {
            return;
        };
        let mut m = Box::new(C64::new(roms));
        m.set_modem(Some(Interface::SwiftLinkDe));
        assert!(m.run_until_ready(5_000_000));
        let p = prg(&[
            entry("One", "one.example:23"),
            entry("Two", "two.example:6400"),
        ]);
        m.load_prg(&p).unwrap();
        assert!(m.type_text_buffered("RUN\n", 2_000_000));
        m.run_cycles(2_000_000);
        let screen = m.screen_text().join("\n");
        // screen_text shows the lower case set as upper case, capitals as #.
        assert!(screen.contains("2 #WO"), "{screen}");
        tap(&mut m, "CRSR_DOWN");
        tap(&mut m, "RETURN");
        let mut dial = None;
        for _ in 0..50 {
            m.run_cycles(20_000);
            for e in m.modem_events() {
                if let ModemEvent::Dial(d) = e {
                    dial = Some(d);
                }
            }
            if dial.is_some() {
                break;
            }
        }
        assert_eq!(dial.as_deref(), Some("two.example:6400"));
        m.modem_connected(Ok(()));
        // A fast stream: far more than the 256-byte ring at 38400 baud.
        let mut data = vec![0x93u8];
        for i in 0..200 {
            // 39 characters: the ring holds only 6 lines, the screen shows 23.
            data.extend(format!("LINE {i:03} {}\r", ".".repeat(30)).bytes());
        }
        m.modem_receive(&data);
        let mut maxfill = 0u8;
        for _ in 0..20_000 {
            m.run_cycles(1000);
            let f = m.peek(0xFD).wrapping_sub(m.peek(0xFE));
            maxfill = maxfill.max(f);
        }
        // RTS off at 200 holds the modem's data before the ring overflows.
        assert!((200..240).contains(&maxfill), "{maxfill}");
        let screen = m.screen_text().join("\n");
        for i in 177..200 {
            assert!(screen.contains(&format!("LINE {i:03}")), "{i}\n{screen}");
        }
        assert_eq!(m.modem().unwrap().backlog(), 0);
        tap(&mut m, "F1");
        m.run_cycles(200_000);
        let ev = m.modem_events();
        assert!(ev.contains(&ModemEvent::Hangup), "{ev:?}");
        assert!(!m.modem().unwrap().carrier());
        let screen = m.screen_text().join("\n");
        assert!(screen.contains("BADLINE TERMINAL"), "{screen}");
    }
}
