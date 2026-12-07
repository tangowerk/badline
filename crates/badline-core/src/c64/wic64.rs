//! WiC64 (#61): the WiFi module on the user port, as the C64 sees it. The core models
//! the transfer side deterministically – data on CIA2 port B, PA2 as direction line
//! (high = C64 sends), the CIA's PC2 pulse after every $DD01 access as the C64's
//! strobe and FLAG2 as the module's – and hands each complete request to the host,
//! which answers it ([`Wic64::pending`], [`Wic64::respond`]). Commands (version,
//! HTTP, TCP, time …) are the host's business, like the modem's network.
//!
//! Sources: WiC64 firmware 2.x `userport.cpp`/`service.cpp`/`protocols/*` and the
//! C64 library `wic64.asm` (both BSD-2-Clause, WiC64-Team) – handshake order and the
//! firmware's delays (5 ms before the first byte of a partial transfer, 1 ms before
//! the first response byte). Per-byte reaction time of the ESP32 interrupt handler
//! is an estimate (verify).

use crate::state::Blank;

/// CPU cycles per millisecond (PAL; the firmware's delays are a few ms, the 4 %
/// NTSC difference does not matter to any client).
const MS: u64 = 985;
/// Cycles from the C64's strobe to the module's FLAG2 edge for a byte handled in
/// the interrupt handler (estimate).
const BYTE_DELAY: u64 = 6;
/// Default transfer timeout of the firmware (no strobe for 1 s aborts a transfer).
const DEFAULT_TIMEOUT_MS: u64 = 1000;

/// Request framing, chosen by the first byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Protocol {
    /// "W", total length lo/hi (header included), command; answer: size hi/lo.
    #[default]
    Legacy,
    /// "R", command, payload length lo/hi; answer: status, size lo/hi.
    Standard,
    /// "E", command, 32-bit payload length; answer: status, 32-bit size.
    Extended,
}

impl Protocol {
    fn from_id(b: u8) -> Option<Protocol> {
        Some(match b {
            b'W' => Protocol::Legacy,
            b'R' => Protocol::Standard,
            b'E' => Protocol::Extended,
            _ => return None,
        })
    }

    /// Header bytes after the protocol id.
    fn header_len(self) -> usize {
        match self {
            Protocol::Legacy | Protocol::Standard => 3,
            Protocol::Extended => 5,
        }
    }
}

/// A complete request for the host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    /// Identifies the request (the cycle it completed in) for [`Wic64::respond`].
    pub id: u64,
    pub protocol: Protocol,
    pub command: u8,
    pub payload: Vec<u8>,
}

/// The host's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Response {
    /// 0 success, 1 internal, 2 client, 3 connection, 4 network, 5 server error
    /// (not sent in the legacy protocol).
    pub status: u8,
    pub data: Vec<u8>,
    /// Size announced in the header when it differs from `data.len()` (legacy quirk).
    pub reported: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Phase {
    /// Waiting for a protocol id (PA2 high).
    #[default]
    Idle,
    /// Receiving the request header.
    Header,
    /// Receiving the payload.
    Payload,
    /// The host works on the request.
    Busy,
    /// Answer ready: the next strobe with PA2 low puts the first byte on the port.
    Ready,
    /// Sending the answer byte by byte.
    Sending,
}

/// The module's transfer side.
#[derive(Clone, Debug, Default)]
pub struct Wic64 {
    phase: Phase,
    protocol: Protocol,
    header: Vec<u8>,
    payload: Vec<u8>,
    /// Payload bytes still expected.
    need: u32,
    /// The request was header-only (changes the firmware's handshakes).
    no_payload: bool,
    /// Request handed to the host while `Busy`.
    current: Option<Request>,
    /// Answer bytes (protocol header + data) and how many are on the port so far.
    out: Vec<u8>,
    header_out: usize,
    pos: usize,
    /// Byte the module drives on PB0-7.
    drive: Option<u8>,
    /// Pending FLAG2 edges (cycle; `u64::MAX` = none), sorted.
    flags: [u64; 2],
    /// Last strobe or state change (transfer timeout).
    since: u64,
    timeout: u64,
    /// Transfer timeout for the next request only (SET_TRANSFER_TIMEOUT).
    custom_timeout: Option<u64>,
    /// Bytes moved (C64 → module, module → C64), for the host's activity display.
    pub sent: u64,
    pub received: u64,
}

impl Wic64 {
    pub fn new() -> Wic64 {
        Wic64 {
            flags: [u64::MAX; 2],
            timeout: DEFAULT_TIMEOUT_MS * MS,
            ..Wic64::default()
        }
    }

    /// Next cycle with a FLAG2 edge.
    pub fn next(&self) -> u64 {
        self.flags[0]
    }

    fn flag_at(&mut self, at: u64) {
        if at < self.flags[0] {
            self.flags = [at, self.flags[0]];
        } else if at < self.flags[1] {
            self.flags[1] = at;
        }
    }

    /// Serve the FLAG2 edge due at `now`; true when CIA2's FLAG input falls.
    pub fn service(&mut self, now: u64) -> bool {
        if now < self.flags[0] {
            return false;
        }
        self.flags = [self.flags[1], u64::MAX];
        true
    }

    /// Byte the module drives on port B (`0xFF` = released, the pull-ups).
    #[inline]
    pub fn pb_pins(&self) -> u8 {
        self.drive.unwrap_or(0xFF)
    }

    /// The C64's strobe (PC2 after a $DD01 read or write) at `now`; `pb` = port B
    /// pins at that moment, `pa2` = direction line.
    pub fn strobe(&mut self, now: u64, pb: u8, pa2: bool) {
        if !matches!(self.phase, Phase::Idle | Phase::Busy)
            && now.saturating_sub(self.since) > self.timeout
        {
            self.abort();
        }
        match self.phase {
            Phase::Idle => {
                // PA2 low: line noise (a stray read after a transfer).
                if !pa2 {
                    return;
                }
                if let Some(p) = Protocol::from_id(pb) {
                    self.protocol = p;
                    self.header.clear();
                    self.phase = Phase::Header;
                    self.timeout = self
                        .custom_timeout
                        .take()
                        .unwrap_or(DEFAULT_TIMEOUT_MS * MS);
                    self.since = now;
                    self.received += 1;
                    // The service task starts the header transfer after 5 ms.
                    self.flag_at(now + 5 * MS);
                }
            }
            Phase::Header => {
                self.since = now;
                self.received += 1;
                self.header.push(pb);
                if self.header.len() < self.protocol.header_len() {
                    self.flag_at(now + BYTE_DELAY);
                    return;
                }
                let h = &self.header;
                let (command, len) = match self.protocol {
                    Protocol::Legacy => (
                        h[2],
                        u16::from_le_bytes([h[0], h[1]]).saturating_sub(4) as u32,
                    ),
                    Protocol::Standard => (h[0], u16::from_le_bytes([h[1], h[2]]) as u32),
                    Protocol::Extended => (h[0], u32::from_le_bytes([h[1], h[2], h[3], h[4]])),
                };
                self.payload.clear();
                self.need = len;
                self.no_payload = len == 0;
                self.current = Some(Request {
                    id: 0,
                    protocol: self.protocol,
                    command,
                    payload: Vec::new(),
                });
                if len == 0 {
                    // Header-only: the next handshake comes with the answer.
                    self.submit(now);
                } else {
                    self.phase = Phase::Payload;
                    // A new (full) receive after a partial one: 5 ms.
                    self.flag_at(now + 5 * MS);
                }
            }
            Phase::Payload => {
                self.since = now;
                self.received += 1;
                self.payload.push(pb);
                self.need -= 1;
                // Every byte is acknowledged, the last one too (final handshake).
                self.flag_at(now + BYTE_DELAY);
                if self.need == 0 {
                    self.submit(now);
                }
            }
            // The firmware ignores requests while a command runs.
            Phase::Busy => {}
            Phase::Ready => {
                // PA2 still high: not ready to receive – noise.
                if pa2 {
                    return;
                }
                self.phase = Phase::Sending;
                self.pos = 0;
                self.put(now);
            }
            Phase::Sending => {
                if self.pos >= self.out.len() {
                    // The C64 read the last byte: the port goes back to input.
                    self.finish();
                } else {
                    self.put(now);
                }
            }
        }
    }

    /// Put the next answer byte on the port and acknowledge it.
    fn put(&mut self, now: u64) {
        self.since = now;
        self.drive = Some(self.out[self.pos]);
        self.pos += 1;
        self.sent += 1;
        // The protocol header goes out as a partial transfer: its last byte is
        // acknowledged only when the data transfer starts 5 ms later.
        let delay = if self.pos == self.header_out && self.out.len() > self.header_out {
            5 * MS
        } else {
            BYTE_DELAY
        };
        self.flag_at(now + delay);
    }

    fn submit(&mut self, now: u64) {
        self.phase = Phase::Busy;
        self.since = now;
        if let Some(r) = &mut self.current {
            r.id = now;
            r.payload = std::mem::take(&mut self.payload);
        }
    }

    fn finish(&mut self) {
        self.phase = Phase::Idle;
        self.drive = None;
        self.out = Vec::new();
        self.pos = 0;
    }

    fn abort(&mut self) {
        self.finish();
        self.current = None;
        self.flags = [u64::MAX; 2];
    }

    /// The request the host has to answer, if any.
    pub fn pending(&self) -> Option<&Request> {
        self.current.as_ref().filter(|_| self.phase == Phase::Busy)
    }

    /// The host's answer to request `id` at `now`; ignored if that request is gone
    /// (aborted, machine reset or state loaded).
    pub fn respond(&mut self, id: u64, r: Response, now: u64) {
        if !self.is_current(id) {
            return;
        }
        let size = r.reported.unwrap_or(r.data.len() as u32);
        let mut out = match self.protocol {
            Protocol::Legacy => vec![(size >> 8) as u8, size as u8],
            Protocol::Standard => vec![r.status, size as u8, (size >> 8) as u8],
            Protocol::Extended => {
                let mut v = vec![r.status];
                v.extend_from_slice(&size.to_le_bytes());
                v
            }
        };
        self.header_out = out.len();
        out.extend_from_slice(&r.data);
        self.out = out;
        self.current = None;
        self.phase = Phase::Ready;
        self.since = now;
        // First handshake 1 ms after the answer is ready (it confirms the change of
        // direction); a header-only request gets one more 5 ms later (the first
        // acknowledged its last header byte).
        self.flag_at(now + MS);
        if self.no_payload {
            self.flag_at(now + 6 * MS);
        }
    }

    fn is_current(&self, id: u64) -> bool {
        self.phase == Phase::Busy && self.current.as_ref().is_some_and(|c| c.id == id)
    }

    /// REBOOT: no answer – one handshake before the restart, one when the firmware
    /// is back (it confirms 2 s after booting; boot time estimated).
    pub fn reboot(&mut self, id: u64, now: u64) {
        if !self.is_current(id) {
            return;
        }
        self.abort();
        self.flag_at(now + BYTE_DELAY);
        self.flag_at(now + 3000 * MS);
    }

    /// End request `id` without an answer (command not supported by its protocol).
    pub fn drop_request(&mut self, id: u64) {
        if self.is_current(id) {
            self.abort();
        }
    }

    /// SET_TRANSFER_TIMEOUT: applies to the next request.
    pub fn set_transfer_timeout(&mut self, ms: u64) {
        self.custom_timeout = Some(ms.max(1) * MS);
    }

    /// Back to idle (power cycle of the C64 does not reset the module, but a host
    /// may).
    pub fn reset(&mut self) {
        self.abort();
    }

    /// A transfer or command is in progress (activity light).
    pub fn active(&self) -> bool {
        self.phase != Phase::Idle
    }
}

crate::unit_enum!(Protocol {
    Legacy,
    Standard,
    Extended
});
crate::unit_enum!(Phase {
    Idle,
    Header,
    Payload,
    Busy,
    Ready,
    Sending
});
crate::fields!(Request {
    id,
    protocol,
    command,
    payload
});
impl Blank for Request {
    fn blank() -> Self {
        Request::default()
    }
}
crate::fields!(Wic64 {
    phase,
    protocol,
    header,
    payload,
    need,
    no_payload,
    current,
    out,
    header_out,
    pos,
    drive,
    flags,
    since,
    timeout,
    custom_timeout,
    sent,
    received
});
impl Blank for Wic64 {
    fn blank() -> Self {
        Wic64::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive a whole exchange from the C64 side, following the library's order.
    fn exchange(w: &mut Wic64, req: &[u8], answer: Response) -> Vec<u8> {
        let mut now = 100;
        let wait = |w: &mut Wic64, now: &mut u64| {
            let at = w.next();
            assert!(at != u64::MAX, "no handshake");
            *now = (*now).max(at);
            assert!(w.service(*now));
        };
        for &b in req {
            w.strobe(now, b, true);
            // A header-only request's last byte is acknowledged with the answer.
            if w.pending().is_none() || w.next() != u64::MAX {
                wait(w, &mut now);
            }
            now += 10;
        }
        let r = w.pending().cloned().expect("request");
        let extra = w.no_payload;
        w.respond(r.id, answer, now);
        if extra {
            wait(w, &mut now);
        }
        // PA2 low, wait for the direction confirmation, dummy read.
        wait(w, &mut now);
        w.strobe(now, 0xFF, false);
        let mut got = Vec::new();
        while w.next() != u64::MAX {
            wait(w, &mut now);
            got.push(w.pb_pins());
            w.strobe(now, w.pb_pins(), false);
            now += 10;
        }
        assert!(!w.active());
        assert_eq!(w.pb_pins(), 0xFF);
        got
    }

    #[test]
    fn standard_request_with_payload() {
        let mut w = Wic64::new();
        let got = exchange(
            &mut w,
            &[b'R', 0xFE, 3, 0, 1, 2, 3],
            Response {
                status: 0,
                data: vec![1, 2, 3],
                reported: None,
            },
        );
        assert_eq!(got, [0, 3, 0, 1, 2, 3]);
    }

    #[test]
    fn header_only_requests_get_an_extra_handshake() {
        let mut w = Wic64::new();
        let got = exchange(
            &mut w,
            &[b'R', 0x00, 0, 0],
            Response {
                status: 0,
                data: b"2.0.0".to_vec(),
                reported: None,
            },
        );
        assert_eq!(got, b"\x00\x05\x002.0.0");
        let mut w = Wic64::new();
        let got = exchange(
            &mut w,
            &[b'W', 4, 0, 0x06],
            Response {
                status: 0,
                data: b"1.2.3.4".to_vec(),
                reported: None,
            },
        );
        assert_eq!(got, b"\x00\x071.2.3.4");
    }

    #[test]
    fn extended_header_and_empty_answer() {
        let mut w = Wic64::new();
        let got = exchange(
            &mut w,
            &[b'E', 0x01, 2, 0, 0, 0, b'x', b'y'],
            Response {
                status: 5,
                data: vec![],
                reported: None,
            },
        );
        assert_eq!(got, [5, 0, 0, 0, 0]);
    }

    #[test]
    fn stray_strobes_and_timeouts() {
        let mut w = Wic64::new();
        // PA2 low or an unknown id: ignored.
        w.strobe(10, b'R', false);
        w.strobe(20, b'Q', true);
        assert!(!w.active());
        // A request abandoned after its id times out; a new one works.
        w.strobe(30, b'R', true);
        assert!(w.active());
        w.service(w.next());
        w.strobe(30 + 2 * DEFAULT_TIMEOUT_MS * MS, 0x55, true);
        assert_eq!(w.phase, Phase::Idle);
        w.strobe(40 + 2 * DEFAULT_TIMEOUT_MS * MS, b'R', true);
        assert_eq!(w.phase, Phase::Header);
        // Answers to unknown requests are dropped.
        w.respond(1234, Response::default(), 0);
        assert_eq!(w.phase, Phase::Header);
    }
}
