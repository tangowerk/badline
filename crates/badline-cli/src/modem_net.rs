//! Network side of the emulated modem (#77/#78): ATD targets become TCP
//! connections (telnet BBSes), with a phone book for short numbers and telnet
//! option negotiation. The emulation thread calls [`NetModem::pump`] after each
//! chunk; connecting runs in a background thread so the emulation never blocks.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use badline_core::c64::C64;
use badline_core::c64::modem::{DialFail, ModemEvent};

/// A phone book entry: `ATDT <number>` (or its position, 1-based) dials `host`.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct Entry {
    pub name: String,
    /// `host` or `host:port` (port 23 when missing).
    pub host: String,
    /// Short number to dial (optional; the position works too).
    #[cfg_attr(feature = "gui", serde(default))]
    pub number: String,
}

/// Bytes the remote side may have queued for the C64 before reading pauses (TCP
/// flow control instead of an unbounded buffer).
const BACKLOG_MAX: usize = 4096;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// What the status line and the Machine page show.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Link {
    #[default]
    Idle,
    Dialing(String),
    Connected(String),
}

pub struct NetModem {
    pub phonebook: Vec<Entry>,
    pub link: Link,
    stream: Option<TcpStream>,
    dialing: Option<Receiver<Result<TcpStream, (DialFail, String)>>>,
    out: Vec<u8>,
    telnet: Telnet,
    /// Bytes both ways since the connection came up.
    pub bytes: (u64, u64),
    /// Sound to play for what just happened (taken by the caller).
    pub cue: Option<Cue>,
}

/// Modem sounds (#78): the dialled digits, then the answer and training tones.
#[derive(Clone, Debug, PartialEq)]
pub enum Cue {
    Dial(String),
    Connect,
}

impl NetModem {
    pub fn new(phonebook: Vec<Entry>) -> NetModem {
        NetModem {
            phonebook,
            link: Link::Idle,
            stream: None,
            dialing: None,
            out: Vec::new(),
            telnet: Telnet::default(),
            bytes: (0, 0),
            cue: None,
        }
    }

    /// Host and port for an ATD target: a phone book number or position, else the
    /// target itself (`host[:port]`, port 23).
    pub fn resolve(&self, target: &str) -> (String, String) {
        let t = target.trim();
        let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
        let only_digits =
            !t.is_empty() && t.chars().all(|c| c.is_ascii_digit() || "-() ".contains(c));
        if only_digits {
            let by_number = self.phonebook.iter().find(|e| {
                !e.number.is_empty()
                    && e.number
                        .chars()
                        .filter(|c| c.is_ascii_digit())
                        .collect::<String>()
                        == digits
            });
            let by_pos = digits
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|i| self.phonebook.get(i));
            if let Some(e) = by_number.or(by_pos) {
                return (e.name.clone(), with_port(&e.host));
            }
        }
        (t.to_string(), with_port(t))
    }

    /// Drop the connection (machine replaced, modem removed).
    pub fn reset(&mut self) {
        self.stream = None;
        self.dialing = None;
        self.out.clear();
        self.link = Link::Idle;
    }

    /// Exchange events and data with the machine's modem; returns notices for the
    /// OSD (connected, failed, closed).
    pub fn pump(&mut self, c64: &mut C64) -> Vec<String> {
        let mut notes = Vec::new();
        let Some(m) = c64.modem() else {
            if self.stream.is_some() || self.dialing.is_some() {
                self.reset();
            }
            return notes;
        };
        // A state load or rewind can bring back a modem that disagrees with the
        // network: the machine's view wins.
        let (carrier, dialing) = (m.carrier(), m.dialing());
        if self.stream.is_some() && !carrier {
            self.reset();
        }
        if self.dialing.is_some() && !dialing {
            self.reset();
        }
        if carrier && self.stream.is_none() {
            c64.modem_carrier_lost();
        }
        for e in c64.modem_events() {
            match e {
                ModemEvent::Dial(target) => {
                    let (name, addr) = self.resolve(&target);
                    let (tx, rx) = channel();
                    let a = addr.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(connect(&a));
                    });
                    self.dialing = Some(rx);
                    self.link = Link::Dialing(name.clone());
                    self.cue = Some(Cue::Dial(target.clone()));
                    notes.push(format!("modem: dialing {name} ({addr})"));
                }
                ModemEvent::Data(d) => self.telnet.encode(&d, &mut self.out),
                ModemEvent::Hangup => {
                    if self.stream.is_some() {
                        notes.push("modem: hung up".into());
                    }
                    self.reset();
                }
            }
        }
        if let Some(rx) = &self.dialing {
            match rx.try_recv() {
                Ok(Ok(s)) => {
                    self.dialing = None;
                    let name = match &self.link {
                        Link::Dialing(n) => n.clone(),
                        _ => String::new(),
                    };
                    self.stream = Some(s);
                    self.telnet = Telnet::default();
                    self.bytes = (0, 0);
                    self.link = Link::Connected(name.clone());
                    c64.modem_connected(Ok(()));
                    self.cue = Some(Cue::Connect);
                    notes.push(format!("modem: connected to {name}"));
                }
                Ok(Err((fail, why))) => {
                    self.dialing = None;
                    self.link = Link::Idle;
                    c64.modem_connected(Err(fail));
                    notes.push(format!("modem: {why}"));
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.dialing = None;
                    self.link = Link::Idle;
                    c64.modem_connected(Err(DialFail::NoCarrier));
                }
            }
        }
        let Some(s) = &mut self.stream else {
            return notes;
        };
        let mut closed = false;
        // Send what the C64 typed.
        while !self.out.is_empty() {
            match s.write(&self.out) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(n) => {
                    self.bytes.0 += n as u64;
                    self.out.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    closed = true;
                    break;
                }
            }
        }
        // Receive while the machine keeps up.
        let mut buf = [0u8; 2048];
        while !closed && c64.modem().is_some_and(|m| m.backlog() < BACKLOG_MAX) {
            match s.read(&mut buf) {
                Ok(0) => closed = true,
                Ok(n) => {
                    self.bytes.1 += n as u64;
                    let mut data = Vec::with_capacity(n);
                    self.telnet.decode(&buf[..n], &mut data, &mut self.out);
                    c64.modem_receive(&data);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => closed = true,
            }
        }
        if closed {
            self.reset();
            c64.modem_carrier_lost();
            notes.push("modem: connection closed".into());
        }
        notes
    }
}

/// Mono samples (-1..1) at `rate` Hz for a cue: DTMF digits (a host name gets
/// digits derived from its letters, like a phone keypad) or the answer tone
/// followed by a training-noise burst.
pub fn cue_sound(cue: &Cue, rate: u32) -> Vec<f32> {
    let rate = rate.max(8000) as f32;
    let mut out = Vec::new();
    let tone = |out: &mut Vec<f32>, f: &[f32], secs: f32, amp: f32| {
        let n = (secs * rate) as usize;
        let start = out.len();
        for i in 0..n {
            let t = i as f32 / rate;
            // 5 ms ramps against clicks.
            let env = (t / 0.005).min(1.0).min((secs - t) / 0.005).max(0.0);
            let v: f32 = f
                .iter()
                .map(|&f| (std::f32::consts::TAU * f * t).sin())
                .sum::<f32>()
                / f.len() as f32;
            out.push(v * env * amp);
        }
        let _ = start;
    };
    let silence = |out: &mut Vec<f32>, secs: f32| {
        out.extend(std::iter::repeat_n(0.0, (secs * rate) as usize))
    };
    match cue {
        Cue::Dial(target) => {
            const LOW: [f32; 4] = [697.0, 770.0, 852.0, 941.0];
            const HIGH: [f32; 3] = [1209.0, 1336.0, 1477.0];
            // Dial tone, then the digits.
            tone(&mut out, &[350.0, 440.0], 0.6, 0.12);
            silence(&mut out, 0.15);
            let keypad = |c: char| -> Option<u8> {
                Some(match c.to_ascii_lowercase() {
                    d @ '0'..='9' => d as u8 - b'0',
                    'a'..='c' => 2,
                    'd'..='f' => 3,
                    'g'..='i' => 4,
                    'j'..='l' => 5,
                    'm'..='o' => 6,
                    'p'..='s' => 7,
                    't'..='v' => 8,
                    'w'..='z' => 9,
                    _ => return None,
                })
            };
            for d in target.chars().filter_map(keypad).take(12) {
                let (row, col) = if d == 0 {
                    (3, 1)
                } else {
                    ((d - 1) / 3, (d - 1) % 3)
                };
                tone(
                    &mut out,
                    &[LOW[row as usize], HIGH[col as usize]],
                    0.07,
                    0.15,
                );
                silence(&mut out, 0.05);
            }
        }
        Cue::Connect => {
            // Ring-back, answer tone (2100 Hz), then training noise.
            tone(&mut out, &[440.0, 480.0], 0.8, 0.1);
            silence(&mut out, 0.3);
            tone(&mut out, &[2100.0], 1.0, 0.12);
            let n = (1.4 * rate) as usize;
            let mut x: u32 = 0x1234_5678;
            let mut lp = 0.0f32;
            for i in 0..n {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (x >> 8) as f32 / (1 << 24) as f32 * 2.0 - 1.0;
                lp += (noise - lp) * 0.35;
                let t = i as f32 / rate;
                let carrier = (std::f32::consts::TAU * 1800.0 * t).sin() * 0.5;
                let env = (t / 0.02).min(1.0).min((1.4 - t) / 0.05).max(0.0);
                out.push((lp * 0.8 + carrier * 0.4) * env * 0.12);
            }
        }
    }
    out
}

fn with_port(host: &str) -> String {
    let h = host.trim();
    // "host:port", "[v6]:port" keep their port; a bare IPv6 address gets brackets.
    if h.starts_with('[') || (h.contains(':') && h.matches(':').count() == 1) {
        h.to_string()
    } else if h.contains(':') {
        format!("[{h}]:23")
    } else {
        format!("{h}:23")
    }
}

fn connect(addr: &str) -> Result<TcpStream, (DialFail, String)> {
    let addrs: Vec<_> = addr
        .to_socket_addrs()
        .map_err(|e| (DialFail::NoCarrier, format!("{addr}: {e}")))?
        .collect();
    let mut last = format!("{addr}: no address");
    for a in addrs {
        match TcpStream::connect_timeout(&a, CONNECT_TIMEOUT) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                s.set_nonblocking(true)
                    .map_err(|e| (DialFail::NoCarrier, e.to_string()))?;
                return Ok(s);
            }
            Err(e) if e.kind() == ErrorKind::TimedOut => {
                return Err((DialFail::NoAnswer, format!("{addr}: no answer")));
            }
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                last = format!("{addr}: busy (connection refused)");
                let _ = &last;
                return Err((DialFail::Busy, last));
            }
            Err(e) => last = format!("{addr}: {e}"),
        }
    }
    Err((DialFail::NoCarrier, last))
}

// Telnet (RFC 854/855): IAC commands are answered so the remote side sends plain
// data; option negotiation refuses everything except ECHO and SUPPRESS-GO-AHEAD
// from the server. Telnet escaping of outgoing $FF starts once the server spoke
// telnet (a raw TCP service gets the bytes unchanged).
const IAC: u8 = 255;
const DONT: u8 = 254;
const DO: u8 = 253;
const WONT: u8 = 252;
const WILL: u8 = 251;
const SB: u8 = 250;
const SE: u8 = 240;

#[derive(Default)]
struct Telnet {
    state: TState,
    active: bool,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum TState {
    #[default]
    Data,
    Iac,
    Opt(u8),
    Sub,
    SubIac,
}

impl Telnet {
    fn decode(&mut self, input: &[u8], data: &mut Vec<u8>, reply: &mut Vec<u8>) {
        for &b in input {
            self.state = match (self.state, b) {
                (TState::Data, IAC) => TState::Iac,
                (TState::Data, _) => {
                    data.push(b);
                    TState::Data
                }
                (TState::Iac, IAC) => {
                    data.push(IAC);
                    TState::Data
                }
                (TState::Iac, WILL | WONT | DO | DONT) => {
                    self.active = true;
                    TState::Opt(b)
                }
                (TState::Iac, SB) => {
                    self.active = true;
                    TState::Sub
                }
                (TState::Iac, _) => {
                    self.active = true;
                    TState::Data
                }
                (TState::Opt(verb), opt) => {
                    let answer = match verb {
                        // Server echo and no go-ahead are fine; anything else: no.
                        WILL if opt == 1 || opt == 3 => Some(DO),
                        WILL => Some(DONT),
                        DO => Some(WONT),
                        _ => None,
                    };
                    if let Some(a) = answer {
                        reply.extend([IAC, a, opt]);
                    }
                    TState::Data
                }
                (TState::Sub, IAC) => TState::SubIac,
                (TState::Sub, _) => TState::Sub,
                (TState::SubIac, SE) => TState::Data,
                (TState::SubIac, _) => TState::Sub,
            };
        }
    }

    fn encode(&self, input: &[u8], out: &mut Vec<u8>) {
        for &b in input {
            out.push(b);
            if b == IAC && self.active {
                out.push(IAC);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telnet_negotiation_is_answered_and_stripped() {
        let mut t = Telnet::default();
        let (mut data, mut reply) = (Vec::new(), Vec::new());
        t.decode(
            &[
                IAC, WILL, 1, b'h', IAC, DO, 24, b'i', IAC, IAC, IAC, SB, 24, 1, IAC, SE, b'!',
            ],
            &mut data,
            &mut reply,
        );
        assert_eq!(data, [b'h', b'i', IAC, b'!']);
        assert_eq!(reply, [IAC, DO, 1, IAC, WONT, 24]);
        let mut out = Vec::new();
        t.encode(&[1, IAC], &mut out);
        assert_eq!(out, [1, IAC, IAC]);
        // Raw TCP: no escaping.
        let mut out = Vec::new();
        Telnet::default().encode(&[IAC], &mut out);
        assert_eq!(out, [IAC]);
    }

    #[test]
    fn phonebook_numbers_and_hosts() {
        let n = NetModem::new(vec![
            Entry {
                name: "A".into(),
                host: "a.example:6400".into(),
                number: "555-1234".into(),
            },
            Entry {
                name: "B".into(),
                host: "b.example".into(),
                number: String::new(),
            },
        ]);
        assert_eq!(n.resolve("5551234").1, "a.example:6400");
        assert_eq!(n.resolve("2").1, "b.example:23");
        assert_eq!(n.resolve("bbs.example.org").1, "bbs.example.org:23");
        assert_eq!(n.resolve("10.0.0.1:64").1, "10.0.0.1:64");
        assert_eq!(n.resolve("9").1, "9:23");
    }

    /// A local telnet-ish server: greets, echoes one line, closes.
    #[test]
    fn dials_a_local_server() {
        use badline_core::c64::Roms;
        use badline_core::c64::modem::Interface;
        use badline_core::machine::Machine;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.write_all(&[IAC, WILL, 1, b'H', b'I']).unwrap();
            let mut seen = Vec::new();
            let mut b = [0u8; 16];
            while !seen.contains(&b'x') {
                let n = s.read(&mut b).unwrap();
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&b[..n]);
            }
            seen
        });
        let mut c64 = C64::new(Roms::synthetic(0xE000));
        c64.set_modem(Some(Interface::SwiftLinkDe));
        let mut net = NetModem::new(Vec::new());
        // Type "ATDT 127.0.0.1:<port>\r" into the ACIA.
        c64.poke(0xDE03, 0x1F);
        c64.poke(0xDE02, 0x0B); // DTR, no interrupts
        let line = format!("ATE0DT 127.0.0.1:{port}\r");
        for b in line.bytes() {
            // Debugger writes go straight to the ACIA; wait for the shifter.
            c64.run_cycles(300);
            c64.poke(0xDE00, b);
        }
        let mut got = Vec::new();
        for i in 0..40_000 {
            c64.run_cycles(150);
            if c64.peek(0xDE01) & 0x08 != 0 {
                got.push(c64.peek(0xDE00));
                // Debug peeks don't clear RDRF: read through the ACIA itself.
                let now = c64.cpu.cycles;
                c64.bus.modem.as_mut().unwrap().acia_read(0, now);
            }
            if i % 20 == 0 {
                net.pump(&mut c64);
                if String::from_utf8_lossy(&got).ends_with("HI") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        assert!(String::from_utf8_lossy(&got).contains("CONNECT"), "{got:?}");
        assert!(String::from_utf8_lossy(&got).ends_with("HI"), "{got:?}");
        assert!(
            matches!(net.link, Link::Connected(_)),
            "{:?} {:?}",
            net.link,
            String::from_utf8_lossy(&got)
        );
        // Send a byte; the server got the telnet answer first.
        c64.poke(0xDE00, b'x');
        for _ in 0..50 {
            c64.run_cycles(2000);
            net.pump(&mut c64);
        }
        let seen = srv.join().unwrap();
        assert_eq!(seen, [IAC, DO, 1, b'x']);
    }
}
