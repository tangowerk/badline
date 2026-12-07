//! WiC64 host side (#61): answers the requests the core's WiC64 hands over – local
//! commands at once, HTTP and TCP on a worker thread – the way the WiC64 firmware
//! 2.x does (`commands/*.cpp`, `httpClient.cpp`, `url.cpp`, `tcpClient.cpp`; BSD-2,
//! WiC64-Team): status codes and messages, legacy error strings ("!0", "!E"), URL
//! expansion (`%ser`, leading `!`, `%mac`), the legacy `.prg` size quirk, the
//! multipart POST body, 8 KB TCP reads. WiFi is always "connected" to one network.
//! Pumped by the GUI emulation thread, the CLI run loop and headless MCP.

use badline_core::c64::C64;
use badline_core::c64::wic64::{Protocol, Request, Response};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Firmware version we answer with (the current release the commands follow).
pub const VERSION: [u8; 4] = [2, 1, 2, 0];
pub const DEFAULT_SERVER: &str = "http://x.wic64.net/prg/";
/// The network the emulated module is "connected" to.
const SSID: &str = "badline";
const RSSI: i32 = -40;
const MAX_URL: usize = 2000;
/// Legacy and standard answers are at most 64 KB; the extended protocol streams more.
const MAX_STANDARD: u64 = 0xFFFF;
const MAX_EXTENDED: u64 = 16 << 20;
const TCP_CHUNK: usize = 8192;
const DEFAULT_REMOTE_TIMEOUT: u64 = 5;

const SUCCESS: u8 = 0;
const INTERNAL_ERROR: u8 = 1;
const CLIENT_ERROR: u8 = 2;
const NETWORK_ERROR: u8 = 4;
const SERVER_ERROR: u8 = 5;

/// GMT offsets of SET_TIMEZONE's index (firmware table).
const TIMEZONES: [i32; 32] = [
    0, 0, 3600, 7200, 7200, 10800, 12600, 14400, 18000, 19800, 21600, 25200, 28800, 32400, 34200,
    36000, 39600, 43200, -39600, -36000, -32400, -28800, -25200, -25200, -21600, -18000, -18000,
    -14400, -12600, -10800, -10800, -3600,
];

/// What the module keeps in its flash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub mac: [u8; 6],
    /// Security token appended to `%mac` (portal identity).
    pub token: String,
    pub server: String,
    /// GMT offset in seconds (SET_TIMEZONE).
    pub gmt_offset: i32,
}

impl Settings {
    /// Fresh settings with a random locally administered MAC.
    pub fn generate() -> Settings {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        h.write_u32(std::process::id());
        let v = h.finish().to_le_bytes();
        let mut mac = [v[0], v[1], v[2], v[3], v[4], v[5]];
        // Locally administered, unicast.
        mac[0] = (mac[0] & 0xFC) | 0x02;
        Settings {
            mac,
            token: String::new(),
            server: DEFAULT_SERVER.into(),
            gmt_offset: 0,
        }
    }

    /// "AA:BB:CC:DD:EE:FF" like the ESP32.
    pub fn mac_string(&self) -> String {
        self.mac
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    }

    pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
        let parts: Vec<u8> = s
            .split([':', '-'])
            .map(|p| u8::from_str_radix(p.trim(), 16))
            .collect::<Result<_, _>>()
            .ok()?;
        parts.try_into().ok()
    }
}

/// What happened, for the host's display and config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Server, time zone or token changed: persist [`NetWic64::settings`].
    Settings,
    /// A network request to this host started.
    Network(String),
}

/// An answer computed off the emulation thread.
struct Done {
    reply: Reply,
    token: Option<String>,
}

#[derive(Default)]
struct Reply {
    status: u8,
    data: Vec<u8>,
    reported: Option<u32>,
    /// New status message (the firmware keeps the last one set).
    message: Option<String>,
}

impl Reply {
    fn data(d: impl Into<Vec<u8>>) -> Reply {
        Reply {
            data: d.into(),
            ..Reply::default()
        }
    }

    /// A string with its terminating zero (`copyString`).
    fn string(s: &str) -> Reply {
        Reply::bytes0(s.as_bytes())
    }

    fn bytes0(b: &[u8]) -> Reply {
        let mut d = b.to_vec();
        d.push(0);
        Reply::data(d)
    }

    /// `Command::status`: legacy requests get `legacy` as their data, the others a
    /// status code and message.
    fn status(legacy: bool, code: u8, message: &str, legacy_message: &str) -> Reply {
        if legacy {
            Reply::data(legacy_message.as_bytes())
        } else {
            Reply {
                status: code,
                message: Some(message.into()),
                ..Reply::default()
            }
        }
    }

    fn error(legacy: bool, code: u8, message: &str) -> Reply {
        Reply::status(legacy, code, message, message)
    }
}

#[derive(Default)]
struct Tcp {
    stream: Option<TcpStream>,
}

impl Tcp {
    fn connected(&mut self) -> bool {
        let Some(s) = &self.stream else { return false };
        let _ = s.set_nonblocking(true);
        let mut b = [0u8; 1];
        let ok = match s.peek(&mut b) {
            Ok(0) => false,
            Ok(_) => true,
            Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
        };
        let _ = s.set_nonblocking(false);
        ok
    }

    fn available(&mut self) -> usize {
        let Some(s) = &self.stream else { return 0 };
        let _ = s.set_nonblocking(true);
        let mut b = vec![0u8; 0x10000];
        let n = s.peek(&mut b).unwrap_or(0);
        let _ = s.set_nonblocking(false);
        n
    }

    fn read(&mut self) -> Vec<u8> {
        let Some(s) = &mut self.stream else {
            return Vec::new();
        };
        let _ = s.set_nonblocking(true);
        let mut b = vec![0u8; TCP_CHUNK];
        let n = s.read(&mut b).unwrap_or(0);
        let _ = s.set_nonblocking(false);
        b.truncate(n);
        b
    }
}

/// The module's host side.
pub struct NetWic64 {
    pub settings: Settings,
    status_message: String,
    post_url: String,
    /// SET_REMOTE_TIMEOUT for the next request (seconds).
    next_remote: Option<u64>,
    remote: u64,
    tcp: Arc<Mutex<Tcp>>,
    job: Option<(u64, Receiver<Done>)>,
    /// Request id handled last (local answers are given at once).
    last: Option<u64>,
    /// Host of the last network request (status line).
    pub host: Option<String>,
}

impl NetWic64 {
    pub fn new(settings: Settings) -> NetWic64 {
        NetWic64 {
            settings,
            status_message: String::new(),
            post_url: String::new(),
            next_remote: None,
            remote: DEFAULT_REMOTE_TIMEOUT,
            tcp: Arc::default(),
            job: None,
            last: None,
            host: None,
        }
    }

    /// Close connections (module pulled, machine replaced).
    pub fn reset(&mut self) {
        self.job = None;
        self.last = None;
        if let Ok(mut t) = self.tcp.lock() {
            t.stream = None;
        }
    }

    /// A network request is running.
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Answer what the machine's WiC64 asks for.
    pub fn pump(&mut self, c64: &mut C64) -> Vec<Event> {
        let mut events = Vec::new();
        if c64.bus.wic64.is_none() {
            if self.job.is_some() || self.last.is_some() {
                self.reset();
            }
            return events;
        }
        if let Some((id, rx)) = &self.job {
            let id = *id;
            match rx.try_recv() {
                Ok(d) => {
                    self.job = None;
                    if let Some(t) = d.token {
                        self.settings.token = t;
                        events.push(Event::Settings);
                    }
                    self.answer(c64, id, d.reply);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.job = None,
            }
        }
        let Some(r) = c64.wic64_pending().cloned() else {
            return events;
        };
        // A state load or reset can bring back an older request: the machine's view
        // wins, a running job for another id is forgotten.
        if self.job.as_ref().is_some_and(|(id, _)| *id == r.id) || self.last == Some(r.id) {
            return events;
        }
        self.job = None;
        self.last = Some(r.id);
        self.remote = self.next_remote.take().unwrap_or(DEFAULT_REMOTE_TIMEOUT);
        self.handle(c64, r, &mut events);
        events
    }

    fn answer(&mut self, c64: &mut C64, id: u64, r: Reply) {
        if let Some(m) = r.message {
            self.status_message = m;
        }
        c64.wic64_respond(
            id,
            Response {
                status: r.status,
                data: r.data,
                reported: r.reported,
            },
        );
    }

    fn handle(&mut self, c64: &mut C64, r: Request, events: &mut Vec<Event>) {
        let legacy = r.protocol == Protocol::Legacy;
        let p = &r.payload;
        let supported = match r.protocol {
            Protocol::Extended => matches!(r.command, 0x01 | 0x0F | 0x28 | 0x2B),
            Protocol::Legacy => r.command != 0x2F,
            Protocol::Standard => true,
        };
        if !supported {
            c64.wic64_host(|w, _| w.drop_request(r.id));
            return;
        }
        let reply = match r.command {
            0x00 => Reply::string(&format!("{}.{}.{}", VERSION[0], VERSION[1], VERSION[2])),
            0x26 => Reply::data(VERSION),
            0x0C => {
                let sep = if legacy { 1 } else { 0 };
                let mut d = Vec::new();
                for f in ["0", SSID, &RSSI.to_string()] {
                    d.extend_from_slice(f.as_bytes());
                    d.push(sep);
                }
                if !legacy {
                    d.push(0xFF);
                }
                Reply::data(d)
            }
            // Connecting always works: the host's network is the WiFi.
            0x02 | 0x0D | 0x2C => Reply::default(),
            0x2F => Reply::data([8]),
            0x14 => Reply::string(&self.settings.mac_string()),
            0x10 => Reply::string(SSID),
            0x11 => Reply::string(&format!("{RSSI}dbm")),
            0x06 => Reply::string(&local_ip()),
            0x12 => Reply::string(&self.settings.server),
            0x08 => {
                self.settings.server = String::from_utf8_lossy(p).into_owned();
                events.push(Event::Settings);
                Reply::default()
            }
            0x17 => Reply::string(&self.settings.gmt_offset.to_string()),
            0x16 => {
                let i = p.get(1).copied().unwrap_or(0) as usize * 10
                    + p.first().copied().unwrap_or(0) as usize;
                if let Some(&o) = TIMEZONES.get(i) {
                    self.settings.gmt_offset = o;
                    events.push(Event::Settings);
                }
                Reply::default()
            }
            0x15 => Reply::string(&local_time(chrono::Utc::now(), self.settings.gmt_offset)),
            0x27 => Reply::error(
                legacy,
                INTERNAL_ERROR,
                "No firmware updates in the emulator",
            ),
            0x29 => {
                c64.wic64_host(|w, now| w.reboot(r.id, now));
                return;
            }
            0x2A => {
                let mut m = self.status_message.clone();
                if p.first().is_some_and(|&b| b != 0) {
                    m = m.to_ascii_lowercase();
                }
                Reply::bytes0(&ascii_to_petscii(&m))
            }
            0x2D | 0x32 => match p.first() {
                None => Reply::error(legacy, CLIENT_ERROR, "Timeout value not specified"),
                Some(0) => Reply::error(legacy, CLIENT_ERROR, "Timeout must be >= 1 second"),
                Some(&s) => {
                    if r.command == 0x2D {
                        c64.wic64_host(|w, _| w.set_transfer_timeout(s as u64 * 1000));
                    } else {
                        self.next_remote = Some(s as u64);
                    }
                    Reply::default()
                }
            },
            0x31 => Reply::error(legacy, INTERNAL_ERROR, "WiC64 is emulated"),
            0xFD => Reply::error(legacy, INTERNAL_ERROR, "Test error"),
            0xFE => Reply::data(p.clone()),
            0x28 => {
                self.post_url = self.expand(&c_str(p));
                Reply::default()
            }
            0x01 | 0x0F | 0x2B | 0x21 | 0x22 | 0x23 | 0x2E | 0x30 | 0xFC => {
                self.spawn(r, events);
                return;
            }
            0x03 | 0x04 | 0x05 | 0x07 | 0x09 | 0x0A | 0x0B | 0x0E | 0x13 | 0x18 | 0x19 | 0x1A
            | 0x1E | 0x1F | 0x20 | 0x24 | 0x25 | 0x63 => Reply::string(&format!(
                "Command ${:02x} has been deprecated since firmware version 2.0.0\r\n",
                r.command
            )),
            c => Reply::error(
                legacy,
                CLIENT_ERROR,
                &format!("Undefined command id 0x{c:02x}"),
            ),
        };
        self.answer(c64, r.id, reply);
    }

    /// `%ser`, a leading `!` and `%mac` (MAC without colons + token); spaces go.
    fn expand(&self, url: &str) -> String {
        let mut u = url.replace(' ', "");
        if u.contains("%ser") {
            u = u.replace("%ser", &self.settings.server);
        }
        if u.starts_with('!') {
            u = u.replace('!', &self.settings.server);
        }
        if u.contains("%mac") {
            let mac = self.settings.mac_string().replace(':', "") + &self.settings.token;
            u = u.replace("%mac", &mac);
        }
        u
    }

    fn spawn(&mut self, r: Request, events: &mut Vec<Event>) {
        let legacy = r.protocol == Protocol::Legacy;
        let limit = if r.protocol == Protocol::Extended {
            MAX_EXTENDED
        } else {
            MAX_STANDARD
        };
        let timeout = Duration::from_secs(self.remote);
        let (tx, rx) = channel();
        let tcp = self.tcp.clone();
        let job: Box<dyn FnOnce() -> Done + Send> = match r.command {
            0x01 | 0x0F => {
                let raw = if r.command == 0x0F {
                    encode(&r.payload)
                } else {
                    c_str(&r.payload)
                };
                let url = self.expand(&raw);
                events.push(Event::Network(host_of(&url)));
                self.host = Some(host_of(&url));
                Box::new(move || http(legacy, &url, None, limit, timeout))
            }
            0x2B => {
                let url = self.post_url.clone();
                events.push(Event::Network(host_of(&url)));
                self.host = Some(host_of(&url));
                let body = r.payload;
                Box::new(move || http(legacy, &url, Some(body), limit, timeout))
            }
            0xFC => {
                let s = r.payload.first().copied().unwrap_or(1) as u64;
                Box::new(move || {
                    std::thread::sleep(Duration::from_secs(s));
                    done(Reply::default())
                })
            }
            _ => {
                if r.command == 0x21 {
                    let target = c_str(&r.payload);
                    events.push(Event::Network(target.clone()));
                    self.host = Some(target);
                }
                Box::new(move || done(tcp_command(&tcp, legacy, r.command, &r.payload)))
            }
        };
        std::thread::spawn(move || {
            let _ = tx.send(job());
        });
        self.job = Some((r.id, rx));
    }
}

fn done(reply: Reply) -> Done {
    Done { reply, token: None }
}

/// The payload as the firmware's `c_str()`: up to the first zero byte.
fn c_str(p: &[u8]) -> String {
    let end = p.iter().position(|&b| b == 0).unwrap_or(p.len());
    String::from_utf8_lossy(&p[..end]).into_owned()
}

/// GET_ENCODED: `<$` + 16-bit length + bytes become lowercase hex digits.
fn encode(p: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < p.len() {
        if p[i] == b'<' && p.get(i + 1) == Some(&b'$') && i + 3 < p.len() {
            let n = u16::from_le_bytes([p[i + 2], p[i + 3]]) as usize;
            i += 4;
            for &b in p.iter().skip(i).take(n) {
                out.push_str(&format!("{b:02x}"));
            }
            i += n;
        } else {
            if p[i] == 0 {
                break;
            }
            out.push(p[i] as char);
            i += 1;
        }
    }
    out
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?']).next().unwrap_or(rest).to_string()
}

const POST_HEADER: &str =
    "--WiC64-Binary-Data\nContent-Disposition: form-data; name=\"data\"\r\n\r\n";
const POST_FOOTER: &str = "\r\n--WiC64-Binary-Data--\r\n";

fn http(legacy: bool, url: &str, body: Option<Vec<u8>>, limit: u64, timeout: Duration) -> Done {
    let fail = |code, msg: &str| done(Reply::status(legacy, code, msg, "!0"));
    if url.is_empty() {
        return fail(CLIENT_ERROR, "URL not specified");
    }
    if url.len() > MAX_URL {
        return fail(CLIENT_ERROR, "URL too long (max 2000 bytes)");
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(10)
        .user_agent(if legacy {
            "ESP32HTTPClient".to_string()
        } else {
            format!(
                "WiC64/wic64.net/{}.{}.{}",
                VERSION[0], VERSION[1], VERSION[2]
            )
        })
        .build()
        .new_agent();
    let res = match body {
        None => agent.get(url).call(),
        Some(b) => {
            let mut full = POST_HEADER.as_bytes().to_vec();
            full.extend_from_slice(&b);
            full.extend_from_slice(POST_FOOTER.as_bytes());
            agent
                .post(url)
                .header(
                    "Content-Type",
                    "multipart/form-data;boundary=\"WiC64-Binary-Data\"",
                )
                .send(&full[..])
        }
    };
    let mut res = match res {
        Ok(r) => r,
        Err(ureq::Error::BadUri(_)) | Err(ureq::Error::Http(_)) => {
            return fail(CLIENT_ERROR, "Malformed URL");
        }
        Err(_) => return fail(NETWORK_ERROR, "Failed to open connection"),
    };
    let code = res.status();
    let token = res
        .headers()
        .get("WiC64-Security-Token")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if code.as_u16() >= 400 {
        let msg = format!(
            "{} {}",
            code.as_u16(),
            code.canonical_reason().unwrap_or("")
        );
        return Done {
            reply: Reply::status(legacy, SERVER_ERROR, msg.trim_end(), "!0"),
            token,
        };
    }
    let mut data = Vec::new();
    if res
        .body_mut()
        .as_reader()
        .take(limit)
        .read_to_end(&mut data)
        .is_err()
    {
        return fail(NETWORK_ERROR, "Failed to read HTTP response");
    }
    let mut reply = Reply::data(data);
    if legacy {
        // Old firmware: a .prg's size is announced without its load address.
        if url.ends_with(".prg") && reply.data.len() > 2 {
            reply.reported = Some(reply.data.len() as u32 - 2);
        }
        // Settings answers of the portal (status 201): the 4th field is the answer.
        let wic64_net =
            url.starts_with("http://x.wic64.net") || url.starts_with("http://t.wic64.net");
        if wic64_net && code.as_u16() == 201 {
            let f = reply.data.split(|&b| b == 1).nth(3).unwrap_or(&[]).to_vec();
            reply = Reply::data(f.split(|&b| b == 0).next().unwrap_or(&[]).to_vec());
        }
    }
    Done { reply, token }
}

fn tcp_command(tcp: &Mutex<Tcp>, legacy: bool, cmd: u8, p: &[u8]) -> Reply {
    let Ok(mut t) = tcp.lock() else {
        return Reply::error(legacy, INTERNAL_ERROR, "TCP client unavailable");
    };
    let closed = || Reply::status(legacy, NETWORK_ERROR, "TCP connection closed", "!E");
    let ok = || Reply::status(legacy, SUCCESS, "Success", "0");
    match cmd {
        0x21 => {
            if p.is_empty() {
                return Reply::status(legacy, CLIENT_ERROR, "No URL specified", "!0");
            }
            t.stream = None;
            let target = c_str(p);
            let (host, port) = target.split_once(':').unwrap_or((&target, "0"));
            let port: u16 = port.trim().parse().unwrap_or(0);
            let stream = (host, port).to_socket_addrs().ok().and_then(|mut a| {
                a.find_map(|a| TcpStream::connect_timeout(&a, Duration::from_secs(5)).ok())
            });
            match stream {
                Some(s) => {
                    let _ = s.set_nodelay(true);
                    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
                    t.stream = Some(s);
                    ok()
                }
                None => Reply::status(legacy, NETWORK_ERROR, "Could not open connection", "!E"),
            }
        }
        0x2E => {
            t.stream = None;
            ok()
        }
        0x30 => {
            if !t.connected() {
                return closed();
            }
            let n = t.available().min(0xFFFF) as u16;
            Reply::data(n.to_le_bytes())
        }
        0x22 => {
            if !t.connected() {
                return closed();
            }
            Reply::data(t.read())
        }
        0x23 => {
            let written = t.stream.as_mut().is_some_and(|s| s.write_all(p).is_ok());
            if !t.connected() {
                closed()
            } else if written {
                ok()
            } else {
                Reply::status(legacy, NETWORK_ERROR, "Failed to write TCP data", "!E")
            }
        }
        _ => Reply::error(legacy, INTERNAL_ERROR, "Unknown TCP command"),
    }
}

/// The host's LAN address (no packet is sent: UDP connect only picks a route).
fn local_ip() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("192.0.2.1:80")?;
            s.local_addr()
        })
        .map_or("0.0.0.0".into(), |a| a.ip().to_string())
}

/// GET_LOCAL_TIME: `%H:%M:%S %d-%m-%Y` at the GMT offset. The firmware configures
/// its clock with a one-hour daylight offset and no rule, so newlib's default (US)
/// rule applies: +1 h from the second Sunday of March to the first Sunday of
/// November, 2:00 local (verify on a real module).
fn local_time(utc: chrono::DateTime<chrono::Utc>, offset: i32) -> String {
    use chrono::{Datelike, NaiveDate, Weekday};
    let std = utc.naive_utc() + chrono::Duration::seconds(offset as i64);
    let year = std.year();
    let nth_sunday = |month: u32, n: u8| {
        NaiveDate::from_weekday_of_month_opt(year, month, Weekday::Sun, n)
            .and_then(|d| d.and_hms_opt(2, 0, 0))
    };
    let dst = match (nth_sunday(3, 2), nth_sunday(11, 1)) {
        (Some(a), Some(b)) => std >= a && std < b - chrono::Duration::hours(1),
        _ => false,
    };
    let t = if dst {
        std + chrono::Duration::hours(1)
    } else {
        std
    };
    t.format("%H:%M:%S %d-%m-%Y").to_string()
}

/// The firmware's `ascii2petscii`.
fn ascii_to_petscii(s: &str) -> Vec<u8> {
    s.bytes()
        .map(|c| match c {
            0x5B..=0x7E => c ^ 0x20,
            b'A'..=b'Z' => c | 0x80,
            _ => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_expand_like_the_firmware() {
        let mut n = NetWic64::new(Settings {
            mac: [0x02, 0x11, 0x22, 0x33, 0x44, 0x55],
            token: "tok".into(),
            server: "http://x.wic64.net/prg/".into(),
            gmt_offset: 0,
        });
        assert_eq!(n.expand("!menue.prg"), "http://x.wic64.net/prg/menue.prg");
        assert_eq!(
            n.expand("%serx.php?m=%mac"),
            "http://x.wic64.net/prg/x.php?m=021122334455tok"
        );
        assert_eq!(n.expand("http://a.b/ c"), "http://a.b/c");
        n.settings.token.clear();
        assert_eq!(n.expand("%mac"), "021122334455");
        assert_eq!(
            encode(b"http://h/?d=<$\x02\x00\xab\x01&x"),
            "http://h/?d=ab01&x"
        );
        assert_eq!(host_of("https://example.org:8080/a?b"), "example.org:8080");
    }

    #[test]
    fn local_time_follows_the_offset_and_us_dst() {
        use chrono::TimeZone;
        let winter = chrono::Utc.with_ymd_and_hms(2026, 1, 15, 12, 0, 0).unwrap();
        assert_eq!(local_time(winter, 3600), "13:00:00 15-01-2026");
        let summer = chrono::Utc.with_ymd_and_hms(2026, 7, 1, 23, 30, 5).unwrap();
        assert_eq!(local_time(summer, 3600), "01:30:05 02-07-2026");
        // 8 March 2026 is the second Sunday.
        let before = chrono::Utc.with_ymd_and_hms(2026, 3, 8, 1, 59, 0).unwrap();
        assert_eq!(local_time(before, 0), "01:59:00 08-03-2026");
        let after = chrono::Utc.with_ymd_and_hms(2026, 3, 8, 2, 0, 0).unwrap();
        assert_eq!(local_time(after, 0), "03:00:00 08-03-2026");
    }

    #[test]
    fn macs_and_petscii() {
        let s = Settings::generate();
        assert_eq!(s.mac[0] & 0x03, 0x02);
        assert_eq!(Settings::parse_mac(&s.mac_string()), Some(s.mac));
        assert_eq!(ascii_to_petscii("Ok a"), b"\xcfK A");
    }

    /// One exchange through the core's WiC64 without a CPU: strobe the request in,
    /// pump until answered, strobe the answer out (header + data).
    fn exchange(c64: &mut C64, net: &mut NetWic64, req: &[u8]) -> Vec<u8> {
        // Request ids are cycle numbers: move on between exchanges.
        c64.run_cycles(100);
        let now = c64.cpu.cycles;
        for &b in req {
            c64.bus.wic64.as_mut().unwrap().strobe(now, b, true);
        }
        for _ in 0..500 {
            net.pump(c64);
            if c64.wic64_pending().is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let w = c64.bus.wic64.as_mut().unwrap();
        w.strobe(now, 0xFF, false);
        let mut out = Vec::new();
        while w.active() {
            assert!(out.len() < 100_000, "transfer does not end");
            out.push(w.pb_pins());
            w.strobe(now, 0xFF, false);
        }
        out
    }

    fn machine() -> (C64, NetWic64) {
        let mut c = C64::new(badline_core::c64::roms::Roms::synthetic(0xE000));
        c.set_wic64(true);
        let mut s = Settings::generate();
        s.mac = [2, 0, 0, 0, 0, 1];
        (c, NetWic64::new(s))
    }

    fn std_req(cmd: u8, payload: &[u8]) -> Vec<u8> {
        let mut v = vec![b'R', cmd, payload.len() as u8, (payload.len() >> 8) as u8];
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn local_commands() {
        let (mut c, mut n) = machine();
        assert_eq!(
            exchange(&mut c, &mut n, &std_req(0x00, &[])),
            b"\x00\x06\x002.1.2\x00"
        );
        assert_eq!(
            exchange(&mut c, &mut n, &std_req(0xFE, b"abc")),
            b"\x00\x03\x00abc"
        );
        assert_eq!(
            exchange(&mut c, &mut n, &std_req(0x14, &[])),
            b"\x00\x12\x0002:00:00:00:00:01\x00"
        );
        // Errors: status code, then the message (PETSCII, upper case kept).
        assert_eq!(exchange(&mut c, &mut n, &std_req(0x31, &[])), [1, 0, 0]);
        let m = exchange(&mut c, &mut n, &std_req(0x2A, &[0]));
        assert_eq!(&m[3..], b"\xd7I\xc3\x36\x34 IS EMULATED\x00");
        // Legacy errors travel as data.
        assert_eq!(
            exchange(&mut c, &mut n, b"W\x04\x00\xfd"),
            b"\x00\x0aTest error"
        );
        // Timezone index 2 (CET) as little-endian ASCII digits... as bytes 2, 0.
        exchange(&mut c, &mut n, &std_req(0x16, &[2, 0]));
        assert_eq!(n.settings.gmt_offset, 3600);
        assert_eq!(
            exchange(&mut c, &mut n, &std_req(0x17, &[])),
            b"\x00\x05\x003600\x00"
        );
    }

    #[test]
    fn http_get_post_and_errors() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let srv = std::thread::spawn(move || {
            for mut rq in server.incoming_requests().take(4) {
                let ua = rq
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("User-Agent"))
                    .map(|h| h.value.to_string())
                    .unwrap_or_default();
                let mut body = Vec::new();
                rq.as_reader().read_to_end(&mut body).unwrap();
                let resp = match rq.url() {
                    "/a.prg" => tiny_http::Response::from_data(b"\x01\x08ab".to_vec()),
                    "/post" => tiny_http::Response::from_data(body),
                    "/ua" => tiny_http::Response::from_data(ua.into_bytes()).with_header(
                        "WiC64-Security-Token: secret"
                            .parse::<tiny_http::Header>()
                            .unwrap(),
                    ),
                    _ => tiny_http::Response::from_data(b"no".to_vec()).with_status_code(404),
                };
                rq.respond(resp).unwrap();
            }
        });
        let (mut c, mut n) = machine();
        let base = format!("http://127.0.0.1:{port}");
        n.settings.server = format!("{base}/");
        // Legacy GET of a .prg: size announced without the load address.
        let url = b"!a.prg";
        let mut req = vec![b'W', (url.len() + 4) as u8, 0, 0x01];
        req.extend_from_slice(url);
        assert_eq!(exchange(&mut c, &mut n, &req), b"\x00\x02\x01\x08ab");
        // Standard GET: user agent, token header remembered.
        let out = exchange(
            &mut c,
            &mut n,
            &std_req(0x01, format!("{base}/ua").as_bytes()),
        );
        assert_eq!(&out[3..], b"WiC64/wic64.net/2.1.2");
        assert_eq!(n.settings.token, "secret");
        // POST: URL first, then the data in the multipart body.
        exchange(
            &mut c,
            &mut n,
            &std_req(0x28, format!("{base}/post").as_bytes()),
        );
        let out = exchange(&mut c, &mut n, &std_req(0x2B, b"\x00\x01\x02"));
        assert_eq!(
            &out[3..],
            [
                POST_HEADER.as_bytes(),
                b"\x00\x01\x02",
                POST_FOOTER.as_bytes()
            ]
            .concat()
        );
        // 404: server error, message via GET_STATUS_MESSAGE.
        let out = exchange(
            &mut c,
            &mut n,
            &std_req(0x01, format!("{base}/x").as_bytes()),
        );
        assert_eq!(out, [5, 0, 0]);
        let m = exchange(&mut c, &mut n, &std_req(0x2A, &[0]));
        assert_eq!(&m[3..], b"404 \xceOT \xc6OUND\x00");
        srv.join().unwrap();
    }

    #[test]
    fn tcp_round_trip() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 5];
            s.read_exact(&mut b).unwrap();
            s.write_all(&b.map(|x| x.to_ascii_uppercase())).unwrap();
            std::thread::sleep(Duration::from_millis(300));
        });
        let (mut c, mut n) = machine();
        let open = exchange(
            &mut c,
            &mut n,
            &std_req(0x21, format!("127.0.0.1:{port}").as_bytes()),
        );
        assert_eq!(open, [0, 0, 0]);
        assert_eq!(
            exchange(&mut c, &mut n, &std_req(0x23, b"hello")),
            [0, 0, 0]
        );
        let mut got = Vec::new();
        for _ in 0..50 {
            let r = exchange(&mut c, &mut n, &std_req(0x22, &[]));
            got.extend_from_slice(&r[3..]);
            if got.len() >= 5 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(got, b"HELLO");
        srv.join().unwrap();
        // The server closed: reads report it.
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            exchange(&mut c, &mut n, &std_req(0x22, &[]))[0],
            NETWORK_ERROR
        );
    }
}
