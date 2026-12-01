//! x64sc as a black-box oracle: process launch and a small client for VICE's binary
//! monitor protocol (API version 2, as documented in the VICE manual, chapter
//! "Binary monitor"). No VICE source is used.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub const CMD_MEM_GET: u8 = 0x01;
pub const CMD_CHECKPOINT_SET: u8 = 0x12;
pub const CMD_REGISTERS_GET: u8 = 0x31;
pub const CMD_REGISTERS_SET: u8 = 0x32;
pub const CMD_BANKS_AVAILABLE: u8 = 0x82;
pub const CMD_REGISTERS_AVAILABLE: u8 = 0x83;
pub const CMD_DISPLAY_GET: u8 = 0x84;
pub const CMD_EXIT: u8 = 0xAA;
pub const CMD_QUIT: u8 = 0xBB;
pub const CMD_AUTOSTART: u8 = 0xDD;

pub const RESP_JAM: u8 = 0x61;
pub const RESP_STOPPED: u8 = 0x62;

/// Common x64sc options for oracle runs: factory defaults (PAL C64, 6569, old CIA),
/// no sound, Pepto palette (like the testbench references), PRGs injected into RAM.
pub fn base_args(cia_new: bool) -> Vec<String> {
    let mut a: Vec<String> = [
        "-default",
        "+sound",
        "-warp",
        // No CRT emulation: plain palette colours (like the testbench references).
        "-VICIIfilter",
        "0",
        // Neutral colour adjustments, else VICE alters the external palette too.
        "-VICIIsaturation",
        "1000",
        "-VICIIcontrast",
        "1000",
        "-VICIIbrightness",
        "1000",
        "-VICIIgamma",
        "1000",
        "-VICIIextpal",
        "-VICIIpalette",
        "pepto-pal.vpl",
        "-autostartprgmode",
        "1",
        "-ciamodel",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.push(if cia_new { "1" } else { "0" }.into());
    a
}

/// badline's power-on RAM pattern (C64C 250469 R4: 00,00,FF,FF,FF,FF,00,00, inverted
/// every $4000, no randomness – `power_on_ram`), so
/// oracle RAM diffs only show real differences. Not used for `vice-suite`: tests like
/// C64/raminitpattern must see VICE's own default.
pub const RAM_INIT: &[&str] = &[
    "-raminitstartvalue",
    "0",
    "-raminitvalueinvert",
    "4",
    "-raminitpatterninvert",
    "16384",
    "-raminitvalueoffset",
    "2",
    "-raminitpatterninvertvalue",
    "255",
    "-raminitstartrandom",
    "0",
    "-raminitrandomchance",
    "0",
];

pub struct Response {
    pub kind: u8,
    pub error: u8,
    pub req: u32,
    pub body: Vec<u8>,
}

pub struct Monitor {
    child: Child,
    stream: TcpStream,
    next_req: u32,
    /// Register name → id (from "registers available").
    pub reg_ids: Vec<(String, u8)>,
    /// Bank name → id (from "banks available").
    pub banks: Vec<(String, u16)>,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Monitor {
    /// Start x64sc with the binary monitor on `port`, stopped at READY.
    pub fn launch(port: u16, cia_new: bool) -> Result<Monitor, String> {
        let mut args = base_args(cia_new);
        args.extend(RAM_INIT.iter().map(|s| s.to_string()));
        Self::launch_args(port, args, None)
    }

    /// Start x64sc with `args` plus the binary monitor on `port`, stopped at READY
    /// (`display`: X display to run on instead of the desktop).
    pub fn launch_args(
        port: u16,
        mut args: Vec<String>,
        display: Option<&str>,
    ) -> Result<Monitor, String> {
        args.extend(
            [
                "-binarymonitor",
                "-binarymonitoraddress",
                &format!("ip4://127.0.0.1:{port}"),
                "-initbreak",
                "ready",
            ]
            .map(String::from),
        );
        let mut cmd = Command::new("x64sc");
        if let Some(d) = display {
            cmd.env_remove("WAYLAND_DISPLAY")
                .env("DISPLAY", d)
                .env("GDK_BACKEND", "x11");
        }
        let child = cmd
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("x64sc: {e}"))?;
        let t = Instant::now();
        let stream = loop {
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(s) => break s,
                Err(_) if t.elapsed() < Duration::from_secs(20) => {
                    std::thread::sleep(Duration::from_millis(100))
                }
                Err(e) => return Err(format!("binary monitor on port {port}: {e}")),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(120)))
            .map_err(|e| e.to_string())?;
        let mut m = Monitor {
            child,
            stream,
            next_req: 1,
            reg_ids: Vec::new(),
            banks: Vec::new(),
        };
        m.wait_for(RESP_STOPPED)?;
        m.load_names()?;
        Ok(m)
    }

    fn read_response(&mut self) -> Result<Response, String> {
        let mut h = [0u8; 12];
        self.stream
            .read_exact(&mut h)
            .map_err(|e| format!("monitor read: {e}"))?;
        if h[0] != 0x02 {
            return Err(format!("monitor: bad STX {:02x}", h[0]));
        }
        let len = u32::from_le_bytes(h[2..6].try_into().unwrap()) as usize;
        let mut body = vec![0; len];
        self.stream
            .read_exact(&mut body)
            .map_err(|e| format!("monitor read: {e}"))?;
        Ok(Response {
            kind: h[6],
            error: h[7],
            req: u32::from_le_bytes(h[8..12].try_into().unwrap()),
            body,
        })
    }

    /// Send a command and return its response (events in between are dropped).
    pub fn command(&mut self, cmd: u8, body: &[u8]) -> Result<Response, String> {
        let req = self.next_req;
        self.next_req += 1;
        let mut msg = vec![0x02, 0x02];
        msg.extend((body.len() as u32).to_le_bytes());
        msg.extend(req.to_le_bytes());
        msg.push(cmd);
        msg.extend(body);
        self.stream
            .write_all(&msg)
            .map_err(|e| format!("monitor write: {e}"))?;
        loop {
            let r = self.read_response()?;
            if r.req == req {
                if r.error != 0 {
                    return Err(format!("monitor command {cmd:02x}: error {:02x}", r.error));
                }
                return Ok(r);
            }
        }
    }

    /// Read events until one of type `kind` arrives.
    pub fn wait_for(&mut self, kind: u8) -> Result<Response, String> {
        loop {
            let r = self.read_response()?;
            if r.kind == kind {
                return Ok(r);
            }
            if r.kind == RESP_JAM && kind == RESP_STOPPED {
                return Ok(r);
            }
        }
    }

    fn load_names(&mut self) -> Result<(), String> {
        let r = self.command(CMD_REGISTERS_AVAILABLE, &[0])?;
        let n = u16::from_le_bytes([r.body[0], r.body[1]]) as usize;
        let mut p = 2;
        for _ in 0..n {
            let size = r.body[p] as usize;
            let id = r.body[p + 1];
            let nl = r.body[p + 3] as usize;
            let name = String::from_utf8_lossy(&r.body[p + 4..p + 4 + nl]).to_string();
            self.reg_ids.push((name, id));
            p += 1 + size;
        }
        let r = self.command(CMD_BANKS_AVAILABLE, &[])?;
        let n = u16::from_le_bytes([r.body[0], r.body[1]]) as usize;
        let mut p = 2;
        for _ in 0..n {
            let size = r.body[p] as usize;
            let id = u16::from_le_bytes([r.body[p + 1], r.body[p + 2]]);
            let nl = r.body[p + 3] as usize;
            let name = String::from_utf8_lossy(&r.body[p + 4..p + 4 + nl]).to_string();
            self.banks.push((name, id));
            p += 1 + size;
        }
        Ok(())
    }

    pub fn bank(&self, name: &str) -> Result<u16, String> {
        self.banks
            .iter()
            .find(|(n, _)| n == name)
            .map(|b| b.1)
            .ok_or_else(|| format!("no bank {name}: {:?}", self.banks))
    }

    /// Exec (op 4) or store (op 2) checkpoint that stops the emulator.
    pub fn checkpoint(&mut self, addr: u16, op: u8) -> Result<(), String> {
        let mut b = Vec::new();
        b.extend(addr.to_le_bytes());
        b.extend(addr.to_le_bytes());
        b.extend([1, 1, op, 0, 0]);
        self.command(CMD_CHECKPOINT_SET, &b).map(|_| ())
    }

    /// Exec checkpoint that stops once and is deleted after the hit.
    pub fn checkpoint_once(&mut self, addr: u16) -> Result<(), String> {
        let mut b = Vec::new();
        b.extend(addr.to_le_bytes());
        b.extend(addr.to_le_bytes());
        b.extend([1, 1, 4, 1, 0]);
        self.command(CMD_CHECKPOINT_SET, &b).map(|_| ())
    }

    /// Set a main CPU register by name (e.g. "PC").
    pub fn set_register(&mut self, name: &str, value: u16) -> Result<(), String> {
        let id = self
            .reg_ids
            .iter()
            .find(|(n, _)| n == name)
            .map(|r| r.1)
            .ok_or_else(|| format!("no register {name}"))?;
        let mut b = vec![0, 1, 0, 3, id];
        b.extend(value.to_le_bytes());
        self.command(CMD_REGISTERS_SET, &b).map(|_| ())
    }

    /// Wait until x64sc exits by itself (e.g. `-limitcycles`).
    pub fn wait_exit(&mut self) -> Result<(), String> {
        self.child.wait().map(|_| ()).map_err(|e| e.to_string())
    }

    /// Autostart a PRG (run after loading); the emulator keeps running.
    pub fn autostart(&mut self, prg: &Path) -> Result<(), String> {
        let name = prg.to_string_lossy();
        let mut b = vec![1, 0, 0, name.len() as u8];
        b.extend(name.as_bytes());
        self.command(CMD_AUTOSTART, &b).map(|_| ())
    }

    /// Resume execution.
    pub fn resume(&mut self) -> Result<(), String> {
        self.command(CMD_EXIT, &[]).map(|_| ())
    }

    /// Main CPU registers by name (PC, A, X, Y, SP, 00, 01, FL, LIN, CYC).
    pub fn registers(&mut self) -> Result<Vec<(String, u16)>, String> {
        let r = self.command(CMD_REGISTERS_GET, &[0])?;
        let n = u16::from_le_bytes([r.body[0], r.body[1]]) as usize;
        let mut out = Vec::new();
        let mut p = 2;
        for _ in 0..n {
            let size = r.body[p] as usize;
            let id = r.body[p + 1];
            let v = u16::from_le_bytes([r.body[p + 2], r.body[p + 3]]);
            if let Some((name, _)) = self.reg_ids.iter().find(|(_, i)| *i == id) {
                out.push((name.clone(), v));
            }
            p += 1 + size;
        }
        Ok(out)
    }

    /// Side-effect-free memory read from `bank` (e.g. "ram", "io", "cpu").
    pub fn memory(&mut self, start: u16, end: u16, bank: &str) -> Result<Vec<u8>, String> {
        let bank = self.bank(bank)?;
        let mut b = vec![0];
        b.extend(start.to_le_bytes());
        b.extend(end.to_le_bytes());
        b.push(0);
        b.extend(bank.to_le_bytes());
        let r = self.command(CMD_MEM_GET, &b)?;
        Ok(r.body[2..].to_vec())
    }

    /// Current VIC-II display buffer cropped to the 384×272 testbench area
    /// (the inner 320×200 window at offset (32, 35)), as palette indices.
    pub fn display(&mut self) -> Result<Vec<u8>, String> {
        let r = self.command(CMD_DISPLAY_GET, &[1, 0])?;
        let b = &r.body;
        let u16at = |p: usize| u16::from_le_bytes([b[p], b[p + 1]]) as usize;
        let fl = u32::from_le_bytes(b[0..4].try_into().unwrap()) as usize;
        let (dw, _dh, xo, yo) = (u16at(4), u16at(6), u16at(8), u16at(10));
        // x64sc 3.10 sends 4 bytes less than the announced buffer length (the last
        // pixels of the bottom row, outside the crop); pad them.
        let bl = u32::from_le_bytes(b[4 + fl..8 + fl].try_into().unwrap()) as usize;
        let mut data = b[8 + fl..].to_vec();
        data.resize(bl.max(data.len()), 0);
        // VICE's buffer rows are one raster line later than its reported inner
        // offset suggests; calibrated so frames match the testbench references.
        let (x0, y0) = (xo - 32, yo - 36);
        let (w, h) = (384, 272);
        let mut out = Vec::with_capacity(w * h);
        for y in 0..h {
            out.extend(data[(y0 + y) * dw + x0..][..w].iter().map(|p| p & 0x0F));
        }
        Ok(out)
    }

    pub fn quit(mut self) {
        let _ = self.command(CMD_QUIT, &[]);
    }
}
