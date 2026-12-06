//! Remote monitor for IDEs (#82): the binary monitor protocol of VICE (API 2, as
//! documented in the VICE manual, chapter "Binary monitor"), so debuggers that speak
//! it (VS64, C64 Studio, IceBroLite, the cc65 VS Code debugger, …) attach to badline.
//!
//! [`Session`] is the protocol state of one connection on top of the core
//! [`Debugger`]: it turns requests into responses and events and runs the machine
//! while the client lets it. The host (headless `badline monitor`, the GUI with
//! `--binmon`) owns the machine and the socket, feeds requests in, calls
//! [`Session::run`] instead of ticking while a client is connected, sends
//! [`Session::take_output`] and carries out the returned [`Action`]s.
//!
//! Behaviour details (event order, resume after reset/autostart, register and bank
//! ids, the CPU history format) follow what x64sc 3.10 answers (black-box probe,
//! SPEC "Remote monitor").

use badline_core::c64::C64;
use badline_core::c64::debug::{Cond, Debugger, Kind, Stop};
use badline_core::machine::Machine;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::Sender;

/// VICE's default binary monitor address.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:6502";

/// Request id of events (not answers to a request).
const EVENT: u32 = 0xFFFF_FFFF;

const MEM_GET: u8 = 0x01;
const MEM_SET: u8 = 0x02;
const CP_GET: u8 = 0x11;
const CP_SET: u8 = 0x12;
const CP_DELETE: u8 = 0x13;
const CP_LIST: u8 = 0x14;
const CP_TOGGLE: u8 = 0x15;
const CONDITION_SET: u8 = 0x22;
const REGS_GET: u8 = 0x31;
const REGS_SET: u8 = 0x32;
const DUMP: u8 = 0x41;
const UNDUMP: u8 = 0x42;
const RESOURCE_GET: u8 = 0x51;
const RESOURCE_SET: u8 = 0x52;
const JAM: u8 = 0x61;
const STOPPED: u8 = 0x62;
const RESUMED: u8 = 0x63;
const ADVANCE: u8 = 0x71;
const KEYBOARD_FEED: u8 = 0x72;
const UNTIL_RETURN: u8 = 0x73;
const PING: u8 = 0x81;
const BANKS: u8 = 0x82;
const REGS_AVAILABLE: u8 = 0x83;
const DISPLAY_GET: u8 = 0x84;
const VICE_INFO: u8 = 0x85;
const HISTORY_GET: u8 = 0x86;
const PALETTE_GET: u8 = 0x91;
const JOYPORT_SET: u8 = 0xA2;
const USERPORT_SET: u8 = 0xB2;
const EXIT: u8 = 0xAA;
const QUIT: u8 = 0xBB;
const RESET: u8 = 0xCC;
const AUTOSTART: u8 = 0xDD;

/// Error codes.
const E_MISSING: u8 = 0x01;
const E_MEMSPACE: u8 = 0x02;
const E_LENGTH: u8 = 0x80;
const E_PARAM: u8 = 0x81;
const E_API: u8 = 0x82;
const E_COMMAND: u8 = 0x83;
const E_FAILED: u8 = 0x8F;

/// Registers: (id, name, bits) in x64sc's order.
const REGS: [(u8, &str, u8); 10] = [
    (3, "PC", 16),
    (0, "A", 8),
    (1, "X", 8),
    (2, "Y", 8),
    (4, "SP", 8),
    (0x37, "00", 8),
    (0x38, "01", 8),
    (5, "FL", 8),
    (0x35, "LIN", 16),
    (0x36, "CYC", 16),
];

/// Memory banks (name, id) as x64sc numbers them ("default" is the CPU view).
const BANKS_LIST: [(&str, u16); 6] = [
    ("default", 0),
    ("cpu", 0),
    ("ram", 1),
    ("rom", 2),
    ("io", 3),
    ("cart", 4),
];

/// One request from the client.
#[derive(Clone, Debug)]
pub struct Request {
    pub api: u8,
    pub id: u32,
    pub cmd: u8,
    pub body: Vec<u8>,
}

/// Take one complete request off the front of `buf` (`Ok(None)`: not complete yet).
pub fn take_request(buf: &mut Vec<u8>) -> Result<Option<Request>, String> {
    if buf.is_empty() {
        return Ok(None);
    }
    if buf[0] != 0x02 {
        return Err(format!("bad start byte {:02x}", buf[0]));
    }
    if buf.len() < 11 {
        return Ok(None);
    }
    let len = u32::from_le_bytes(buf[2..6].try_into().unwrap()) as usize;
    if len > 16 << 20 {
        return Err(format!("request body too long ({len} bytes)"));
    }
    if buf.len() < 11 + len {
        return Ok(None);
    }
    let req = Request {
        api: buf[1],
        id: u32::from_le_bytes(buf[6..10].try_into().unwrap()),
        cmd: buf[10],
        body: buf[11..11 + len].to_vec(),
    };
    buf.drain(..11 + len);
    Ok(Some(req))
}

/// One response or event frame.
fn frame(kind: u8, err: u8, req: u32, body: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(12 + body.len());
    f.extend([0x02, 0x02]);
    f.extend((body.len() as u32).to_le_bytes());
    f.push(kind);
    f.push(err);
    f.extend(req.to_le_bytes());
    f.extend(body);
    f
}

/// What the host has to do after a request.
pub enum Action {
    None,
    /// Load and start a file like a drag & drop (`run` false: load only).
    Autostart {
        path: PathBuf,
        run: bool,
    },
    /// Cold start (machine replaced, media kept where the host can).
    PowerCycle,
    /// Quit the emulator.
    Quit,
    /// Joystick in port 1 or 2 (index 0/1), bits up/down/left/right/fire.
    Joy {
        port: usize,
        value: u8,
    },
    Warp(bool),
    /// Replace the machine (undump of a savestate).
    Replace(Box<C64>),
}

/// A VICE checkpoint: one or more debugger breakpoints (exec + load are two).
#[derive(Clone, Debug)]
struct Checkpoint {
    cn: u32,
    from: u16,
    to: u16,
    stop: bool,
    op: u8,
    temporary: bool,
    ids: Vec<u32>,
    has_cond: bool,
}

/// Protocol state of one client connection.
pub struct Session {
    dbg: Debugger,
    cps: Vec<Checkpoint>,
    next_cn: u32,
    stopped: bool,
    out: Vec<u8>,
    keys: VecDeque<u8>,
    /// Warp as the host has it (resource `WarpMode`).
    pub warp: bool,
    palette: [[u8; 3]; 16],
}

impl Session {
    /// A new connection: the machine keeps running until the client stops it.
    pub fn new(palette: [[u8; 3]; 16]) -> Session {
        let mut dbg = Debugger::new();
        dbg.stop_on_trap = false;
        Session {
            dbg,
            cps: Vec::new(),
            next_cn: 1,
            stopped: false,
            out: Vec::new(),
            keys: VecDeque::new(),
            warp: false,
            palette,
        }
    }

    /// The client holds the machine (the host does not run it).
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Bytes to send to the client.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    /// Handle one request.
    pub fn command(&mut self, c64: &mut C64, req: &Request) -> Action {
        if !(1..=2).contains(&req.api) {
            self.error(req.id, E_API);
            return Action::None;
        }
        // Any command but exit stops the machine first.
        if !self.stopped && req.cmd != EXIT {
            self.dbg.cancel_step();
            self.stop(c64);
        }
        match self.dispatch(c64, req) {
            Ok(a) => a,
            Err(code) => {
                self.error(req.id, code);
                Action::None
            }
        }
    }

    /// Run the machine for up to `cycles` unless the client holds it. Returns
    /// whether it stopped (breakpoint, finished step, JAM).
    pub fn run(&mut self, c64: &mut C64, cycles: u64) -> bool {
        if self.stopped {
            return true;
        }
        if !self.keys.is_empty() {
            let (a, _) = self.keys.as_slices();
            let n = c64.queue_keys(a);
            self.keys.drain(..n);
        }
        let end = c64.cpu.cycles + cycles;
        while c64.cpu.cycles < end {
            match self.dbg.run(c64, end - c64.cpu.cycles) {
                Stop::Limit | Stop::Trap(_) => {}
                Stop::Step => self.stop(c64),
                Stop::Jammed => {
                    self.stopped = true;
                    let pc = c64.cpu.pc;
                    self.out.extend(frame(JAM, 0, EVENT, &pc.to_le_bytes()));
                }
                Stop::Exec { id, .. } | Stop::Mem { id, .. } | Stop::Raster { id, .. } => {
                    let Some(i) = self.cps.iter().position(|c| c.ids.contains(&id)) else {
                        continue;
                    };
                    let body = self.cp_info(i, true);
                    self.out.extend(frame(CP_GET, 0, EVENT, &body));
                    let cp = &self.cps[i];
                    let stop = cp.stop;
                    if cp.temporary {
                        self.delete(i);
                    }
                    if stop {
                        self.stop(c64);
                    }
                }
            }
            if self.stopped {
                break;
            }
        }
        self.stopped
    }

    fn error(&mut self, req: u32, code: u8) {
        self.out.extend(frame(0, code, req, &[]));
    }

    /// Enter the monitor: register info and stopped events.
    fn stop(&mut self, c64: &C64) {
        self.stopped = true;
        let regs = regs_body(c64);
        self.out.extend(frame(REGS_GET, 0, EVENT, &regs));
        self.out
            .extend(frame(STOPPED, 0, EVENT, &c64.cpu.pc.to_le_bytes()));
    }

    fn resume(&mut self, c64: &C64) {
        self.stopped = false;
        self.out
            .extend(frame(RESUMED, 0, EVENT, &c64.cpu.pc.to_le_bytes()));
    }

    fn reply(&mut self, req: &Request, body: &[u8]) {
        self.out.extend(frame(req.cmd, 0, req.id, body));
    }

    fn cp_info(&self, i: usize, hit: bool) -> Vec<u8> {
        let cp = &self.cps[i];
        let breaks = self.dbg.breaks();
        let mine = || breaks.iter().filter(|b| cp.ids.contains(&b.id));
        let hits: u64 = mine().map(|b| b.hits).sum();
        let ignore: u32 = mine().map(|b| b.ignore).max().unwrap_or(0);
        let enabled = mine().any(|b| b.enabled);
        let mut b = Vec::with_capacity(23);
        b.extend(cp.cn.to_le_bytes());
        b.push(hit as u8);
        b.extend(cp.from.to_le_bytes());
        b.extend(cp.to.to_le_bytes());
        b.push(cp.stop as u8);
        b.push(enabled as u8);
        b.push(cp.op);
        b.push(cp.temporary as u8);
        b.extend((hits.min(u32::MAX as u64) as u32).to_le_bytes());
        b.extend(ignore.to_le_bytes());
        b.push(cp.has_cond as u8);
        b.push(0);
        b
    }

    fn delete(&mut self, i: usize) {
        let cp = self.cps.remove(i);
        for id in cp.ids {
            self.dbg.remove(id);
        }
    }

    fn find(&self, body: &[u8]) -> Result<usize, u8> {
        let cn = u32::from_le_bytes(body.get(..4).ok_or(E_LENGTH)?.try_into().unwrap());
        self.cps.iter().position(|c| c.cn == cn).ok_or(E_MISSING)
    }

    fn dispatch(&mut self, c64: &mut C64, req: &Request) -> Result<Action, u8> {
        let b = &req.body;
        let need = |n: usize| if b.len() < n { Err(E_LENGTH) } else { Ok(()) };
        let u16at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        match req.cmd {
            MEM_GET => {
                need(8)?;
                let (from, to, space, bank) = (u16at(1), u16at(3), b[5], u16at(6));
                let n = (to.wrapping_sub(from) as usize) + 1;
                let mut body = Vec::with_capacity(2 + n);
                body.extend((n as u16).to_le_bytes());
                for i in 0..n {
                    body.push(read(c64, space, bank, from.wrapping_add(i as u16))?);
                }
                self.reply(req, &body);
            }
            MEM_SET => {
                need(8)?;
                let (from, to, space, bank) = (u16at(1), u16at(3), b[5], u16at(6));
                let n = (to.wrapping_sub(from) as usize) + 1;
                need(8 + n)?;
                for i in 0..n {
                    write(c64, space, bank, from.wrapping_add(i as u16), b[8 + i])?;
                }
                self.reply(req, &[]);
            }
            CP_GET => {
                let i = self.find(b)?;
                let body = self.cp_info(i, false);
                self.out.extend(frame(CP_GET, 0, req.id, &body));
            }
            CP_SET => {
                need(8)?;
                let (from, to) = (u16at(0), u16at(2));
                let (stop, enabled, op, temporary) = (b[4] != 0, b[5] != 0, b[6], b[7] != 0);
                if op & 7 == 0 || b.get(8).is_some_and(|&m| m != 0) {
                    return Err(E_PARAM);
                }
                let mut kinds = Vec::new();
                if op & 4 != 0 {
                    kinds.push(Kind::Exec);
                }
                match op & 3 {
                    3 => kinds.push(Kind::Access),
                    1 => kinds.push(Kind::Read),
                    2 => kinds.push(Kind::Write),
                    _ => {}
                }
                let mut ids = Vec::new();
                for k in kinds {
                    let id = self.dbg.add(k, from, to, None).map_err(|_| E_FAILED)?;
                    self.dbg.get_mut(id).expect("just added").enabled = enabled;
                    ids.push(id);
                }
                self.cps.push(Checkpoint {
                    cn: self.next_cn,
                    from: from.min(to),
                    to: from.max(to),
                    stop,
                    op: op & 7,
                    temporary,
                    ids,
                    has_cond: false,
                });
                self.next_cn += 1;
                let body = self.cp_info(self.cps.len() - 1, false);
                self.out.extend(frame(CP_GET, 0, req.id, &body));
            }
            CP_DELETE => {
                let i = self.find(b)?;
                self.delete(i);
                self.reply(req, &[]);
            }
            CP_LIST => {
                for i in 0..self.cps.len() {
                    let body = self.cp_info(i, false);
                    self.out.extend(frame(CP_GET, 0, req.id, &body));
                }
                self.reply(req, &(self.cps.len() as u32).to_le_bytes());
            }
            CP_TOGGLE => {
                need(5)?;
                let i = self.find(b)?;
                for id in self.cps[i].ids.clone() {
                    if let Some(br) = self.dbg.get_mut(id) {
                        br.enabled = b[4] != 0;
                    }
                }
                self.reply(req, &[]);
            }
            CONDITION_SET => {
                need(5)?;
                let i = self.find(b)?;
                let len = b[4] as usize;
                need(5 + len)?;
                let text = String::from_utf8_lossy(&b[5..5 + len]);
                let cond = Cond::parse_vice(&text).map_err(|_| E_FAILED)?;
                for id in self.cps[i].ids.clone() {
                    if let Some(br) = self.dbg.get_mut(id) {
                        br.cond = Some(cond.clone());
                    }
                }
                self.cps[i].has_cond = true;
                self.reply(req, &[]);
            }
            REGS_GET => {
                need(1)?;
                if b[0] != 0 {
                    return Err(E_MEMSPACE);
                }
                self.reply(req, &regs_body(c64));
            }
            REGS_SET => {
                need(3)?;
                if b[0] != 0 {
                    return Err(E_MEMSPACE);
                }
                let count = u16at(1) as usize;
                let mut p = 3;
                for _ in 0..count {
                    need(p + 1)?;
                    let size = b[p] as usize;
                    need(p + 1 + size)?;
                    if size < 3 {
                        return Err(E_LENGTH);
                    }
                    let (id, v) = (b[p + 1], u16at(p + 2));
                    let cpu = &mut c64.cpu;
                    match id {
                        0 => cpu.a = v as u8,
                        1 => cpu.x = v as u8,
                        2 => cpu.y = v as u8,
                        3 => cpu.set_pc(v),
                        4 => cpu.s = v as u8,
                        5 => cpu.p = v as u8 | 0x20,
                        0x37 => c64.poke(0, v as u8),
                        0x38 => c64.poke(1, v as u8),
                        0x35 | 0x36 => {}
                        _ => return Err(E_MISSING),
                    }
                    p += 1 + size;
                }
                let body = regs_body(c64);
                self.out.extend(frame(REGS_GET, 0, req.id, &body));
            }
            DUMP => {
                need(3)?;
                let len = b[2] as usize;
                need(3 + len)?;
                let path = String::from_utf8_lossy(&b[3..3 + len]).into_owned();
                std::fs::write(&path, c64.save_state()).map_err(|_| E_FAILED)?;
                self.reply(req, &[]);
            }
            UNDUMP => {
                need(1)?;
                let len = b[0] as usize;
                need(1 + len)?;
                let path = String::from_utf8_lossy(&b[1..1 + len]).into_owned();
                let data = std::fs::read(&path).map_err(|_| E_FAILED)?;
                let m = C64::from_state(&data).map_err(|_| E_FAILED)?;
                self.reply(req, &m.cpu.pc.to_le_bytes());
                return Ok(Action::Replace(Box::new(m)));
            }
            RESOURCE_GET => {
                need(1)?;
                let name = String::from_utf8_lossy(b.get(1..1 + b[0] as usize).ok_or(E_LENGTH)?);
                if !name.eq_ignore_ascii_case("WarpMode") {
                    return Err(E_MISSING);
                }
                let mut body = vec![1, 4];
                body.extend((self.warp as u32).to_le_bytes());
                self.reply(req, &body);
            }
            RESOURCE_SET => {
                need(2)?;
                let nl = b[1] as usize;
                need(3 + nl)?;
                let name = String::from_utf8_lossy(&b[2..2 + nl]).into_owned();
                let vl = b[2 + nl] as usize;
                need(3 + nl + vl)?;
                let raw = &b[3 + nl..3 + nl + vl];
                if !name.eq_ignore_ascii_case("WarpMode") {
                    return Err(E_MISSING);
                }
                let on = if b[0] == 0 {
                    let t = String::from_utf8_lossy(raw);
                    t.trim().parse::<i64>().map_err(|_| E_PARAM)? != 0
                } else {
                    raw.iter().any(|&v| v != 0)
                };
                self.warp = on;
                self.reply(req, &[]);
                return Ok(Action::Warp(on));
            }
            ADVANCE => {
                need(3)?;
                self.dbg.begin_advance(u16at(1).max(1) as u64, b[0] != 0);
                self.reply(req, &[]);
                self.resume(c64);
            }
            KEYBOARD_FEED => {
                need(1)?;
                let len = b[0] as usize;
                need(1 + len)?;
                self.keys.extend(
                    b[1..1 + len]
                        .iter()
                        .map(|&c| if c == b'\n' { 0x0D } else { c }),
                );
                self.reply(req, &[]);
            }
            UNTIL_RETURN => {
                self.dbg.begin_step_out(c64);
                self.reply(req, &[]);
                self.resume(c64);
            }
            PING => self.reply(req, &[]),
            BANKS => {
                let mut body = (BANKS_LIST.len() as u16).to_le_bytes().to_vec();
                for (name, id) in BANKS_LIST {
                    body.push(3 + name.len() as u8);
                    body.extend(id.to_le_bytes());
                    body.push(name.len() as u8);
                    body.extend(name.as_bytes());
                }
                self.reply(req, &body);
            }
            REGS_AVAILABLE => {
                need(1)?;
                if b[0] != 0 {
                    return Err(E_MEMSPACE);
                }
                let mut body = (REGS.len() as u16).to_le_bytes().to_vec();
                for (id, name, bits) in REGS {
                    body.extend([3 + name.len() as u8, id, bits, name.len() as u8]);
                    body.extend(name.as_bytes());
                }
                self.reply(req, &body);
            }
            DISPLAY_GET => {
                need(2)?;
                if b[1] != 0 {
                    return Err(E_PARAM);
                }
                let vic = &c64.bus.vic;
                let t = vic.timing();
                let (w, h) = (t.fb_width, t.lines as usize);
                let mut body = Vec::with_capacity(21 + w * h);
                body.extend(13u32.to_le_bytes());
                for v in [w, h, t.column_of_x(24), 0x33, 320, 200] {
                    body.extend((v as u16).to_le_bytes());
                }
                body.push(8);
                body.extend(((w * h) as u32).to_le_bytes());
                body.extend(vic.last_frame[..w * h].iter().map(|p| p & 0x0F));
                self.reply(req, &body);
            }
            VICE_INFO => self.reply(req, &[4, 3, 10, 0, 0, 4, 0, 0, 0, 0]),
            HISTORY_GET => {
                need(5)?;
                if b[0] != 0 {
                    return Err(E_MEMSPACE);
                }
                let want = u32::from_le_bytes(b[1..5].try_into().unwrap()) as usize;
                let len = self.dbg.history().len();
                let n = want.min(len);
                let mut body = (n as u32).to_le_bytes().to_vec();
                for e in self.dbg.history().skip(len - n) {
                    let regs: [(u8, u16); 8] = [
                        (3, e.pc),
                        (0, e.a as u16),
                        (1, e.x as u16),
                        (2, e.y as u16),
                        (4, e.s as u16),
                        (5, e.p as u16),
                        (0x35, e.line),
                        (0x36, e.raster_cycle as u16),
                    ];
                    body.push((2 + regs.len() * 4 + 8 + 1 + 4) as u8);
                    body.extend((regs.len() as u16).to_le_bytes());
                    for (id, v) in regs {
                        body.extend([3, id]);
                        body.extend(v.to_le_bytes());
                    }
                    body.extend(e.cycle.to_le_bytes());
                    body.push(4);
                    body.extend(e.bytes);
                    body.push(c64.peek(e.pc.wrapping_add(3)));
                }
                self.reply(req, &body);
            }
            PALETTE_GET => {
                let mut body = 16u16.to_le_bytes().to_vec();
                for [r, g, bl] in self.palette {
                    body.extend([3, r, g, bl]);
                }
                self.reply(req, &body);
            }
            JOYPORT_SET => {
                need(4)?;
                let port = u16at(0) as usize;
                if port > 1 {
                    return Err(E_MISSING);
                }
                self.reply(req, &[]);
                return Ok(Action::Joy {
                    port,
                    value: u16at(2) as u8 & 0x1F,
                });
            }
            USERPORT_SET => {
                need(2)?;
                self.reply(req, &[]);
            }
            EXIT => {
                self.reply(req, &[]);
                self.resume(c64);
            }
            QUIT => {
                self.reply(req, &[]);
                return Ok(Action::Quit);
            }
            RESET => {
                need(1)?;
                let action = match b[0] {
                    0 => {
                        c64.reset();
                        Action::None
                    }
                    1 => Action::PowerCycle,
                    8..=11 => Action::None,
                    _ => return Err(E_PARAM),
                };
                self.reply(req, &[]);
                self.resume(c64);
                return Ok(action);
            }
            AUTOSTART => {
                need(4)?;
                let len = b[3] as usize;
                need(4 + len)?;
                let path = PathBuf::from(String::from_utf8_lossy(&b[4..4 + len]).into_owned());
                if !path.exists() {
                    return Err(E_FAILED);
                }
                self.reply(req, &[]);
                self.resume(c64);
                return Ok(Action::Autostart {
                    path,
                    run: b[0] != 0,
                });
            }
            _ => return Err(E_COMMAND),
        }
        Ok(Action::None)
    }
}

fn regs_body(c64: &C64) -> Vec<u8> {
    let cpu = &c64.cpu;
    let vic = &c64.bus.vic;
    let vals: [u16; 10] = [
        cpu.pc,
        cpu.a as u16,
        cpu.x as u16,
        cpu.y as u16,
        cpu.s as u16,
        c64.peek(0) as u16,
        c64.peek(1) as u16,
        cpu.p as u16,
        vic.line,
        vic.cycle as u16,
    ];
    let mut b = (REGS.len() as u16).to_le_bytes().to_vec();
    for ((id, _, _), v) in REGS.iter().zip(vals) {
        b.extend([3, *id]);
        b.extend(v.to_le_bytes());
    }
    b
}

/// Read through memspace (0 = C64, 1-2 = drives 8/9) and bank.
fn read(c64: &C64, space: u8, bank: u16, a: u16) -> Result<u8, u8> {
    match space {
        0 => {}
        1..=4 => {
            return Ok(c64
                .bus
                .iec
                .drives
                .get(space as usize - 1)
                .and_then(|d| d.as_deref())
                .map_or(0, |d| d.bus.peek(a)));
        }
        _ => return Err(E_MEMSPACE),
    }
    Ok(match bank {
        0 | 4 => c64.peek(a),
        1 => c64.bus.ram[a as usize],
        2 => {
            let r = &c64.bus.roms;
            match a {
                0xA000..=0xBFFF => r.basic[(a - 0xA000) as usize],
                0xD000..=0xDFFF => r.chargen[(a - 0xD000) as usize],
                0xE000..=0xFFFF => r.kernal[(a - 0xE000) as usize],
                _ => c64.bus.ram[a as usize],
            }
        }
        3 => match a {
            0xD000..=0xDFFF => c64.bus.io_peek(a),
            _ => c64.peek(a),
        },
        _ => return Err(E_PARAM),
    })
}

fn write(c64: &mut C64, space: u8, bank: u16, a: u16, v: u8) -> Result<(), u8> {
    match space {
        0 => {}
        1..=4 => {
            let Some(d) = c64
                .bus
                .iec
                .drives
                .get_mut(space as usize - 1)
                .and_then(|d| d.as_deref_mut())
            else {
                return Ok(());
            };
            if a < 0x800 {
                d.bus.ram[a as usize] = v;
                d.invalidate_idle();
            }
            return Ok(());
        }
        _ => return Err(E_MEMSPACE),
    }
    match bank {
        0 | 3 | 4 => c64.poke(a, v),
        1 => c64.bus.ram[a as usize] = v,
        2 => {}
        _ => return Err(E_PARAM),
    }
    Ok(())
}

/// What the network side hands to the host.
#[derive(Clone, Debug)]
pub enum Event {
    /// A client connected; its responses go to this sender.
    Connected(Sender<Vec<u8>>),
    Request(Request),
    Disconnected,
}

/// Listen on `addr` (one client at a time, like VICE) and hand everything to `post`
/// (the host's command channel). Returns once the socket is bound.
pub fn listen(addr: &str, post: impl Fn(Event) -> bool + Send + 'static) -> Result<(), String> {
    let listener = TcpListener::bind(addr).map_err(|e| format!("binary monitor {addr}: {e}"))?;
    std::thread::Builder::new()
        .name("binmon".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                if !serve_client(stream, &post) {
                    return;
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// One connection; false when the host is gone.
fn serve_client(mut stream: TcpStream, post: &impl Fn(Event) -> bool) -> bool {
    let _ = stream.set_nodelay(true);
    let Ok(mut writer) = stream.try_clone() else {
        return true;
    };
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let w = std::thread::spawn(move || {
        for chunk in rx {
            if writer.write_all(&chunk).is_err() {
                break;
            }
        }
        let _ = writer.shutdown(std::net::Shutdown::Both);
    });
    if !post(Event::Connected(tx)) {
        return false;
    }
    let mut buf = Vec::new();
    let mut chunk = [0u8; 65536];
    let mut alive = true;
    'conn: loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
        loop {
            match take_request(&mut buf) {
                Ok(Some(req)) => {
                    if !post(Event::Request(req)) {
                        alive = false;
                        break 'conn;
                    }
                }
                Ok(None) => break,
                Err(_) => break 'conn,
            }
        }
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
    alive &= post(Event::Disconnected);
    let _ = w.join();
    alive
}

/// Headless host (`badline monitor`): a C64 at real-time speed (or warp) that a
/// remote debugger controls. Media go through the MCP tools (same loading rules).
pub fn serve_headless(
    addr: &str,
    roms_dir: PathBuf,
    file: Option<PathBuf>,
    mut warp: bool,
) -> Result<(), String> {
    use serde_json::json;
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};
    let c64 = Box::new(C64::new(crate::roms::load(&roms_dir)?));
    let mut state = crate::mcp::State::with_c64(c64, roms_dir);
    // Lines typed into the keyboard buffer once BASIC waits for input – after the
    // machine left the editor in between (a LOAD), so the program starts under the
    // monitor and a checkpoint at its first instruction stops it.
    let mut typing: VecDeque<&'static str> = VecDeque::new();
    let mut left_editor = false;
    // The first line goes in at once (BASIC is at READY after the autostart reset).
    let mut fresh = true;
    let mut feeding: Vec<u8> = Vec::new();
    let autostart = |state: &mut crate::mcp::State,
                     typing: &mut VecDeque<&'static str>,
                     path: &std::path::Path,
                     run: bool| {
        typing.clear();
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let disk = ["d64", "g64", "scp", "p64", "nib", "nbz"].contains(&ext.as_str());
        let typed = disk || ext == "prg" || ext == "t64";
        let r = state
            .tool("machine_reset", &json!({"power_on": true, "boot": true}))
            .and_then(|_| {
                state.tool(
                    "load_file",
                    &json!({"path": path.to_string_lossy(), "run": run && !typed}),
                )
            });
        if let Err(e) = r {
            eprintln!("autostart {}: {e}", path.display());
            return;
        }
        if disk {
            typing.push_back("LOAD\"*\",8,1\r");
        }
        if run && typed {
            typing.push_back("RUN\r");
        }
    };
    if let Some(f) = &file {
        autostart(&mut state, &mut typing, f, true);
    }
    let (tx, rx) = std::sync::mpsc::channel::<Event>();
    listen(addr, move |e| tx.send(e).is_ok())?;
    eprintln!("badline binary monitor on {addr} (VICE protocol)");
    let ntsc = state.c64_mut().expect("a C64").bus.vic.timing().mains_hz == 60;
    let palette = badline_core::c64::palette::for_machine("colodore", ntsc).expect("built in");
    let mut client: Option<(Session, Sender<Vec<u8>>)> = None;
    let mut next = Instant::now();
    loop {
        let c64 = state.c64_mut().expect("a C64");
        c64.set_audio_rate(0);
        let t = c64.bus.vic.timing();
        let frame_cycles = t.cycles as u64 * t.lines as u64;
        let frame_time = Duration::from_secs_f64(frame_cycles as f64 / c64.clock_hz() as f64);
        let stopped = client.as_ref().is_some_and(|c| c.0.stopped());
        let wait = if stopped {
            Duration::from_millis(200)
        } else if warp {
            Duration::ZERO
        } else {
            next.saturating_duration_since(Instant::now())
        };
        let mut events = Vec::new();
        match rx.recv_timeout(wait) {
            Ok(e) => events.push(e),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        events.extend(rx.try_iter());
        for e in events {
            match e {
                Event::Connected(out) => {
                    let mut s = Session::new(palette);
                    s.warp = warp;
                    client = Some((s, out));
                    eprintln!("monitor client connected");
                }
                Event::Disconnected => {
                    client = None;
                    eprintln!("monitor client gone");
                }
                Event::Request(req) => {
                    let Some((s, out)) = &mut client else {
                        continue;
                    };
                    let action = s.command(state.c64_mut().expect("a C64"), &req);
                    let _ = out.send(s.take_output());
                    match action {
                        Action::None => {}
                        Action::Quit => return Ok(()),
                        Action::Autostart { path, run } => {
                            autostart(&mut state, &mut typing, &path, run);
                            left_editor = false;
                            fresh = true;
                            feeding.clear();
                        }
                        Action::PowerCycle => {
                            let _ = state.tool("machine_reset", &json!({"power_on": true}));
                        }
                        Action::Joy { port, value } => {
                            let input = &mut state.c64_mut().expect("a C64").bus.input;
                            if port == 0 {
                                input.joy1 = value;
                            } else {
                                input.joy2 = value;
                            }
                        }
                        Action::Warp(on) => warp = on,
                        Action::Replace(m) => state.set_c64(m),
                    }
                }
            }
        }
        if client.as_ref().is_some_and(|c| c.0.stopped()) {
            continue;
        }
        if !warp && Instant::now() < next {
            continue;
        }
        let c64 = state.c64_mut().expect("a C64");
        let pc = c64.cpu.pc;
        let editor = (0xE5CD..=0xE5D6).contains(&pc) && c64.bus.ram[0xC6] == 0;
        if !feeding.is_empty() {
            // The KERNAL buffer holds 10 keys: the rest of a line follows as it drains.
            let n = c64.queue_keys(&feeding);
            feeding.drain(..n);
        } else if !editor {
            left_editor = true;
        } else if (left_editor || fresh)
            && let Some(line) = typing.pop_front()
        {
            // The first line goes in at once, later ones after the editor was left.
            feeding = line.as_bytes().to_vec();
            let n = c64.queue_keys(&feeding);
            feeding.drain(..n);
            left_editor = false;
            fresh = false;
        }
        match &mut client {
            Some((s, out)) => {
                s.run(c64, frame_cycles);
                let o = s.take_output();
                if !o.is_empty() {
                    let _ = out.send(o);
                }
            }
            None => c64.run_cycles(frame_cycles),
        }
        c64.sync_drives();
        next += frame_time;
        let now = Instant::now();
        if now > next + Duration::from_millis(100) {
            next = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use badline_core::c64::roms::Roms;

    fn req(id: u32, cmd: u8, body: &[u8]) -> Request {
        Request {
            api: 2,
            id,
            cmd,
            body: body.to_vec(),
        }
    }

    /// Split output into (type, error, request id, body).
    fn frames(mut b: &[u8]) -> Vec<(u8, u8, u32, Vec<u8>)> {
        let mut out = Vec::new();
        while !b.is_empty() {
            let len = u32::from_le_bytes(b[2..6].try_into().unwrap()) as usize;
            out.push((
                b[6],
                b[7],
                u32::from_le_bytes(b[8..12].try_into().unwrap()),
                b[12..12 + len].to_vec(),
            ));
            b = &b[12 + len..];
        }
        out
    }

    /// LDX #0; loop: STX $D020; INX; JMP loop at $1000.
    fn machine() -> C64 {
        let mut m = C64::new(Roms::synthetic(0xE000));
        for (i, b) in [0xA2, 0x00, 0x8E, 0x20, 0xD0, 0xE8, 0x4C, 0x02, 0x10]
            .iter()
            .enumerate()
        {
            m.poke(0x1000 + i as u16, *b);
        }
        m.cpu.set_pc(0x1000);
        m.cpu.p |= 0x04;
        m
    }

    #[test]
    fn framing() {
        let mut buf = vec![2, 2, 1, 0, 0, 0, 7, 0, 0, 0, 0x31, 0, 2, 2];
        let r = take_request(&mut buf).unwrap().unwrap();
        assert_eq!((r.id, r.cmd, r.body.as_slice()), (7, 0x31, &[0u8][..]));
        assert_eq!(buf, [2, 2]);
        assert!(take_request(&mut buf).unwrap().is_none());
        assert!(take_request(&mut vec![9]).is_err());
    }

    #[test]
    fn stop_checkpoint_and_step() {
        let mut m = machine();
        let mut s = Session::new([[0; 3]; 16]);
        // A command while running stops first: registers + stopped, then the answer.
        s.command(&mut m, &req(1, PING, &[]));
        let f = frames(&s.take_output());
        assert_eq!(
            f.iter().map(|x| (x.0, x.2)).collect::<Vec<_>>(),
            [(REGS_GET, EVENT), (STOPPED, EVENT), (PING, 1)]
        );
        assert!(s.stopped());
        // Store checkpoint on $D020 that stops; condition X == 3 (hex radix).
        let mut b = vec![0x20, 0xD0, 0x20, 0xD0, 1, 1, 2, 0];
        s.command(&mut m, &req(2, CP_SET, &b));
        let f = frames(&s.take_output());
        assert_eq!((f[0].0, f[0].3.len(), f[0].3[11]), (CP_GET, 23, 2));
        b = vec![1, 0, 0, 0, 6];
        b.extend(b"X == 3");
        s.command(&mut m, &req(3, CONDITION_SET, &b));
        assert_eq!(frames(&s.take_output())[0].0, CONDITION_SET);
        s.command(&mut m, &req(4, EXIT, &[]));
        let f = frames(&s.take_output());
        assert_eq!((f[1].0, f[1].2), (RESUMED, EVENT));
        assert!(s.run(&mut m, 1_000_000));
        let f = frames(&s.take_output());
        assert_eq!(f[0].0, CP_GET);
        assert_eq!(f[0].3[4], 1, "currently hit");
        assert_eq!((f[1].0, f[2].0), (REGS_GET, STOPPED));
        assert_eq!(m.cpu.x, 3);
        assert_eq!(m.cpu.pc, 0x1005);
        // Advance 2 instructions: INX, JMP.
        s.command(&mut m, &req(5, ADVANCE, &[0, 2, 0]));
        s.take_output();
        // (The checkpoint does not match on the way: X is 4 at the next STX.)
        assert!(s.run(&mut m, 1_000_000));
        let f = frames(&s.take_output());
        assert_eq!(f.last().unwrap().0, STOPPED);
        assert_eq!(m.cpu.pc, 0x1002);
        assert_eq!(m.cpu.x, 4);
        // Memory get and registers set.
        s.command(&mut m, &req(6, MEM_GET, &[0, 0, 0x10, 2, 0x10, 0, 1, 0]));
        let f = frames(&s.take_output());
        assert_eq!(f[0].3, [3, 0, 0xA2, 0, 0x8E]);
        s.command(&mut m, &req(7, REGS_SET, &[0, 1, 0, 3, 0, 0x55, 0]));
        let f = frames(&s.take_output());
        assert_eq!((f[0].0, f[0].2), (REGS_GET, 7));
        assert_eq!(m.cpu.a, 0x55);
        // History: the last instructions with 4 bytes each.
        s.command(&mut m, &req(8, HISTORY_GET, &[0, 2, 0, 0, 0]));
        let f = frames(&s.take_output());
        let h = &f[0].3;
        assert_eq!(h[..4], [2, 0, 0, 0]);
        assert_eq!(h[4] as usize, h.len() / 2 - 2 - 1);
        // Errors: unknown command, short body, missing checkpoint.
        s.command(&mut m, &req(9, 0x77, &[]));
        s.command(&mut m, &req(10, MEM_GET, &[0]));
        s.command(&mut m, &req(11, CP_DELETE, &[9, 0, 0, 0]));
        let f = frames(&s.take_output());
        assert_eq!(
            f.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(),
            [(0, E_COMMAND), (0, E_LENGTH), (0, E_MISSING)]
        );
    }
}
