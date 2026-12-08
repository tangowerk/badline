//! Minimal MCP server (streamable HTTP transport, JSON responses only, no SSE).
//!
//! Endpoint: `POST /mcp` with JSON-RPC 2.0. Binds to localhost by default and rejects
//! foreign `Origin` headers (DNS-rebinding protection). One machine per server process.

use std::path::PathBuf;

use badline_core::c64::C64;
use badline_core::c64::cia::CiaModel;
use badline_core::c64::input::{
    JOY_DOWN, JOY_FIRE, JOY_LEFT, JOY_RIGHT, JOY_UP, Key, LightPen, PenKind, PotDevice, key_by_name,
};
use badline_core::cpu::disasm;
use badline_core::machine::{BareMachine, Machine};
use serde_json::{Value, json};
use tiny_http::{Header, Method, Response, Server};

use crate::{roms, screenshot, util};

const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_RUN_CYCLES: u64 = 2_000_000_000;
const MAX_STEP: u64 = 100_000;
const MAX_TRACE_LINES: usize = 200;

/// An HTTP response of the MCP endpoint.
pub type HttpResponse = Response<std::io::Cursor<Vec<u8>>>;

/// Headless MCP server with its own machine.
pub fn serve(listen: &str, roms_dir: PathBuf) -> Result<(), String> {
    let server = Server::http(listen).map_err(|e| format!("bind {listen}: {e}"))?;
    eprintln!("badline MCP server on http://{listen}/mcp");
    let m = match new_c64(&roms_dir) {
        Ok(c) => {
            eprintln!("machine: C64 (ROMs from {})", roms_dir.display());
            Mach::C64(c)
        }
        Err(e) => {
            eprintln!("machine: bare 6510 ({e})");
            Mach::Bare(new_bare())
        }
    };
    let mut state = State::new(m, roms_dir);
    http_loop(&server, None, |body| state.handle_http(body));
    Ok(())
}

/// MCP endpoint whose requests are answered elsewhere (the GUI's emulation thread,
/// [`State::embedded`]): `handle` gets the POST body and returns the response.
/// `listen` may use port 0 (a free port is picked); the bound address is returned.
/// With `token`, only requests carrying `Authorization: Bearer <token>` get through
/// (the coach's private endpoint, #109).
pub fn serve_with(
    listen: &str,
    token: Option<String>,
    handle: impl FnMut(&str) -> HttpResponse + Send + 'static,
) -> Result<std::net::SocketAddr, String> {
    let server = Server::http(listen).map_err(|e| format!("bind {listen}: {e}"))?;
    let addr = server
        .server_addr()
        .to_ip()
        .ok_or_else(|| format!("bind {listen}: not an IP address"))?;
    if token.is_none() {
        eprintln!("badline MCP server on http://{addr}/mcp (GUI machine)");
    }
    let mut handle = handle;
    std::thread::Builder::new()
        .name("mcp".into())
        .spawn(move || http_loop(&server, token.as_deref(), &mut handle))
        .map_err(|e| e.to_string())?;
    Ok(addr)
}

/// A random bearer token for a private endpoint (from the OS's hashed randomness).
pub fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    (0..4)
        .map(|i| {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i);
            h.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
            );
            format!("{:016x}", h.finish())
        })
        .collect()
}

fn http_loop(server: &Server, token: Option<&str>, mut handle: impl FnMut(&str) -> HttpResponse) {
    for mut req in server.incoming_requests() {
        let authorized = token.is_none_or(|t| {
            req.headers().iter().any(|h| {
                h.field.equiv("Authorization")
                    && h.value.as_str().strip_prefix("Bearer ") == Some(t)
            })
        });
        let origin_ok = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("Origin"))
            .is_none_or(|h| {
                let o = h.value.as_str();
                o.starts_with("http://127.0.0.1")
                    || o.starts_with("http://localhost")
                    || o.starts_with("http://[::1]")
            });
        let path = req.url().split('?').next().unwrap_or("").to_string();
        let resp = if !origin_ok {
            Response::from_string("forbidden origin").with_status_code(403)
        } else if !authorized {
            Response::from_string("unauthorized").with_status_code(401)
        } else if path != "/mcp" {
            Response::from_string("not found").with_status_code(404)
        } else {
            match req.method() {
                Method::Post => {
                    let mut body = String::new();
                    if req.as_reader().read_to_string(&mut body).is_err() {
                        Response::from_string("bad body").with_status_code(400)
                    } else {
                        handle(&body)
                    }
                }
                Method::Delete => Response::from_string("").with_status_code(200),
                _ => Response::from_string("method not allowed").with_status_code(405),
            }
        };
        let _ = req.respond(resp);
    }
}

enum Mach {
    Bare(BareMachine),
    C64(Box<C64>),
}

impl Mach {
    fn dynm(&mut self) -> &mut dyn Machine {
        match self {
            Mach::Bare(m) => m,
            Mach::C64(m) => m.as_mut(),
        }
    }

    fn c64(&mut self) -> Result<&mut C64, String> {
        match self {
            Mach::C64(m) => Ok(m),
            Mach::Bare(_) => Err("not a C64 – use machine_reset with machine=\"c64\"".into()),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Mach::Bare(_) => "bare",
            Mach::C64(_) => "c64",
        }
    }
}

fn new_bare() -> BareMachine {
    let mut m = BareMachine::new();
    m.cpu.set_pc(0);
    m
}

fn new_c64(dir: &std::path::Path) -> Result<Box<C64>, String> {
    Ok(Box::new(C64::new(roms::load(dir)?)))
}

/// Switch `old` off and on: a fresh machine with the same chips (VIC, SID, CIA,
/// board, digi boost), control-port devices and cartridge (reset). RAM gets the
/// power-on pattern; drives start empty.
fn cold_start(old: &mut C64) -> Box<C64> {
    let mut fresh = Box::new(C64::new(old.bus.roms.clone()));
    fresh.set_vic_model(old.bus.vic.model);
    fresh.set_sid_model(old.bus.sid.model());
    fresh.set_sid_board(old.bus.sid.board());
    fresh.set_sid_digiboost(old.bus.sid.digiboost());
    fresh.set_cia_model(old.bus.cia1.model);
    for port in 0..2 {
        fresh.set_port_device(port, old.port_device(port));
    }
    if let Some(mut c) = old.bus.cart.take() {
        c.reset(0);
        fresh.bus.set_cartridge(Some(*c));
    }
    fresh
}

/// Live display telemetry (GUI) as JSON for the `display` tool.
pub type TelemetryFn = Box<dyn Fn() -> Value + Send>;

/// GUI actions (`gui` tool, badline --mcp): the window's side answers.
pub type GuiFn = Box<dyn Fn(Value) -> Result<String, String> + Send>;

pub struct State {
    m: Mach,
    roms_dir: PathBuf,
    session: String,
    /// Host directories on virtual drives 8/9 (changes are written back after each call).
    host_dirs: [Option<PathBuf>; 2],
    /// Named in-memory savestates (tool `state`).
    slots: std::collections::BTreeMap<String, Slot>,
    /// Embedded in the GUI: the machine is lent for each call ([`State::lend`]),
    /// it stays a C64, and the `display` tool reports the display telemetry.
    telemetry: Option<TelemetryFn>,
    gui: Option<GuiFn>,
    /// Network side of the modem (headless only; the GUI pumps its own).
    net: crate::modem_net::NetModem,
    /// Network side of the WiC64 (headless only).
    wic: crate::wic64_net::NetWic64,
    /// Debug API (#134): watchpoints, raster breakpoints, conditions, history.
    dbg: badline_core::c64::debug::Debugger,
    /// AI agent (#109): recording, study, rules, practice.
    pub agent: crate::agent::Session,
}

/// An in-memory savestate with the host directories its virtual drives write back to.
struct Slot {
    data: Vec<u8>,
    host_dirs: [Option<PathBuf>; 2],
    cycles: u64,
}

fn header(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap()
}

impl State {
    fn new(m: Mach, roms_dir: PathBuf) -> State {
        State {
            m,
            roms_dir,
            session: format!("badline-{}", std::process::id()),
            host_dirs: [None, None],
            slots: std::collections::BTreeMap::new(),
            telemetry: None,
            gui: None,
            net: crate::modem_net::NetModem::new(Vec::new()),
            wic: crate::wic64_net::NetWic64::new(crate::wic64_net::Settings::generate()),
            dbg: Default::default(),
            agent: Default::default(),
        }
    }

    /// State for the GUI's machine: lend it with [`lend`](Self::lend) before
    /// [`handle_http`](Self::handle_http), take it back with
    /// [`give_back`](Self::give_back).
    pub fn embedded(roms_dir: PathBuf, telemetry: TelemetryFn) -> State {
        let mut s = State::new(Mach::Bare(new_bare()), roms_dir);
        s.telemetry = Some(telemetry);
        s
    }

    /// The window's actions for the `gui` tool.
    pub fn set_gui(&mut self, f: GuiFn) {
        self.gui = Some(f);
    }

    pub fn lend(&mut self, c64: Box<C64>) {
        self.m = Mach::C64(c64);
    }

    /// Headless state around a C64 (remote monitor host): tools run on it with
    /// [`tool`](Self::tool), the host runs it through [`c64_mut`](Self::c64_mut).
    pub fn with_c64(c64: Box<C64>, roms_dir: PathBuf) -> State {
        State::new(Mach::C64(c64), roms_dir)
    }

    /// Run one tool directly (no JSON-RPC around it).
    pub fn tool(&mut self, name: &str, args: &Value) -> Result<String, String> {
        self.call_tool(name, args)
    }

    pub fn c64_mut(&mut self) -> Option<&mut C64> {
        match &mut self.m {
            Mach::C64(c) => Some(c),
            Mach::Bare(_) => None,
        }
    }

    /// Replace the machine.
    pub fn set_c64(&mut self, c64: Box<C64>) {
        self.m = Mach::C64(c64);
    }

    /// The machine after the call (a new one if a tool replaced it).
    /// The MCP session id (for responses made outside [`handle_http`](Self::handle_http)).
    pub fn session_id(&self) -> &str {
        &self.session
    }

    pub fn give_back(&mut self) -> Option<Box<C64>> {
        match std::mem::replace(&mut self.m, Mach::Bare(new_bare())) {
            Mach::C64(c) => Some(c),
            Mach::Bare(_) => None,
        }
    }

    pub fn handle_http(&mut self, body: &str) -> HttpResponse {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":format!("parse error: {e}")}});
                return json_response(&err, 400);
            }
        };
        let replies: Vec<Value> = match parsed {
            Value::Array(items) => items
                .into_iter()
                .filter_map(|m| self.handle_msg(m))
                .collect(),
            m => self.handle_msg(m).into_iter().collect(),
        };
        match replies.len() {
            0 => Response::from_string("").with_status_code(202),
            1 => {
                json_response(&replies[0], 200).with_header(header("Mcp-Session-Id", &self.session))
            }
            _ => json_response(&Value::Array(replies), 200)
                .with_header(header("Mcp-Session-Id", &self.session)),
        }
    }

    /// Returns `None` for notifications and responses.
    fn handle_msg(&mut self, msg: Value) -> Option<Value> {
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(Value::as_str)?;
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let version = PROTOCOL_VERSIONS
                    .iter()
                    .find(|v| **v == requested)
                    .unwrap_or(&PROTOCOL_VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "badline", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "badline M9: C64 (6510 + PLA memory map, cycle-exact CIAs with keyboard matrix/joysticks/TOD, \
                cycle-stepped VIC-II (PAL 6569/8565, NTSC 6567R8/R56A/8562 – machine_reset preset) with bad lines/BA stalls/all graphics modes/border/sprites with collisions, light pen (tool lightpen, screenshot coordinates), stock ROMs; SID 6581/8580 digital part + 6581 filter (8580 filter bypassed) – tools audio, sid_state; true-drive 1541 with D64/G64/SCP read+write, motor/head inertia, seeded RPM wobble and read noise – tool disk, load_file .d64; cartridges – load_file .crt, tool cart; datasette with TAP playback/recording – load_file .tap, tool tape; savestates to .bls files or named slots – tool state) or a bare 6510 on flat RAM (machine_reset machine=bare). Addresses accept $C000, 0xC000 or decimal. \
                C64 flow: machine_reset(boot=true) -> load_file(prg, run=true) or type_text -> run -> screen_text or screenshot; keys/joystick/lightpen for direct input; load_file(tune.sid, song) -> audio(seconds, path) records the SID as WAV. \
                Bare flow: write_memory/load_file -> set_registers(pc) -> step/run -> get_registers/read_memory."
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tool_list(self.telemetry.is_some())})),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                self.pump_modem();
                let r = if name == "screenshot" {
                    self.screenshot(&args)
                } else if name == "agent" {
                    let r = match self.m.c64() {
                        Ok(m) => crate::agent::tool_content(&mut self.agent, m, &args),
                        Err(e) => Err(e),
                    };
                    self.after_tool(name, &args);
                    r
                } else {
                    self.call_tool(name, &args)
                        .map(|text| json!([{"type":"text","text":text}]))
                };
                self.pump_modem();
                let r = match (r, self.sync_host_dirs()) {
                    (Ok(c), Ok(note)) if !note.is_empty() => {
                        let mut c = c;
                        if let Some(arr) = c.as_array_mut() {
                            arr.push(json!({"type":"text","text":note}));
                        }
                        Ok(c)
                    }
                    (Ok(_), Err(e)) => Err(e),
                    (r, _) => r,
                };
                Ok(match r {
                    Ok(content) => json!({"content": content}),
                    Err(e) => json!({"content":[{"type":"text","text":e}],"isError":true}),
                })
            }
            _ => Err(json!({"code":-32601,"message":format!("method not found: {method}")})),
        };
        Some(match result {
            Ok(r) => json!({"jsonrpc":"2.0","id":id,"result":r}),
            Err(e) => json!({"jsonrpc":"2.0","id":id,"error":e}),
        })
    }

    /// C64 screenshot as MCP image content (PNG), optionally also written to `path`.
    fn screenshot(&mut self, a: &Value) -> Result<Value, String> {
        use base64::Engine;
        let m = self.m.c64()?;
        if let Some(frames) = a.get("frames").map(num).transpose()? {
            let target = m.bus.vic.frame + frames.min(1000);
            while m.bus.vic.frame < target {
                m.tick();
            }
        }
        let live = a.get("live").and_then(Value::as_bool).unwrap_or(false);
        if live {
            m.bus.vic.flush();
        }
        let fb = if live {
            &m.bus.vic.fb[..]
        } else {
            &m.bus.vic.last_frame[..]
        };
        let t = m.bus.vic.timing();
        let crop = screenshot::Crop::for_timing(
            a.get("crop").and_then(Value::as_str).unwrap_or("visible"),
            t,
        )?;
        let scale = a.get("scale").map(num).transpose()?.unwrap_or(2) as usize;
        let png = screenshot::png_of(fb, t, crop, scale)?;
        let mut text = format!(
            "frame {} ({}), raster line {} cycle {}",
            m.bus.vic.frame,
            if live {
                "live, partly drawn"
            } else {
                "last complete"
            },
            m.bus.vic.line,
            m.bus.vic.cycle
        );
        if let Some(path) = a.get("path").and_then(Value::as_str) {
            std::fs::write(path, &png).map_err(|e| format!("{path}: {e}"))?;
            text.push_str(&format!(", written to {path}"));
        }
        let data = base64::engine::general_purpose::STANDARD.encode(&png);
        Ok(json!([
            {"type":"image","data":data,"mimeType":"image/png"},
            {"type":"text","text":text}
        ]))
    }

    /// Attach a 1541 as `device` if none is there (or `dos` asks for another ROM) and
    /// let its DOS boot.
    fn attach_drive(&mut self, device: u8, dos: Option<&str>) -> Result<(), String> {
        let m = self.m.c64()?;
        if m.drive(device).is_some() && dos.is_none() {
            return Ok(());
        }
        let model = roms::DriveModel::by_name(dos.unwrap_or("ii"))?;
        let rom = roms::load_dos(&self.roms_dir, model)?;
        m.set_drive(device, Some(rom));
        // DOS boot (RAM test, init) takes ~1.2 s; until then the drive ignores ATN.
        m.run_cycles(1_500_000);
        Ok(())
    }

    /// Tool `state`: save/load the whole machine to a file or a named in-memory slot.
    fn state_tool(&mut self, a: &Value) -> Result<String, String> {
        use badline_core::state::{self, MachineKind};
        let action = a.get("action").and_then(Value::as_str).unwrap_or("list");
        let path = a.get("path").and_then(Value::as_str);
        let slot = a.get("slot").and_then(Value::as_str);
        let overwrite = a.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
        let target = || match (path, slot) {
            (Some(_), Some(_)) => Err("give either path or slot, not both".to_string()),
            (None, None) => Err(format!("{action} needs path or slot")),
            _ => Ok(()),
        };
        let kb = |n: usize| n.div_ceil(1024);
        match action {
            "list" => {
                if self.slots.is_empty() {
                    return Ok("no slots\n".into());
                }
                Ok(self
                    .slots
                    .iter()
                    .map(|(name, s)| {
                        let kind = match state::kind(&s.data) {
                            Ok(MachineKind::Bare) => "bare",
                            _ => "c64",
                        };
                        format!(
                            "{name}: {kind}, cycle {}, {} KB\n",
                            s.cycles,
                            kb(s.data.len())
                        )
                    })
                    .collect())
            }
            "delete" => {
                let name = slot.ok_or("delete needs slot")?;
                self.slots
                    .remove(name)
                    .map(|_| format!("slot {name} deleted\n"))
                    .ok_or(format!("no slot {name}"))
            }
            "save" => {
                target()?;
                self.sync_host_dirs()?;
                let (data, cycles) = match &mut self.m {
                    Mach::C64(m) => (m.save_state(), m.cpu.cycles),
                    Mach::Bare(m) => (m.save_state(), m.cpu.cycles),
                };
                let size = kb(data.len());
                if let Some(p) = path {
                    let p = std::path::Path::new(p);
                    if p.exists() && !overwrite {
                        return Err(format!(
                            "{} exists – pick a new file or pass overwrite=true",
                            p.display()
                        ));
                    }
                    std::fs::write(p, &data).map_err(|e| format!("{}: {e}", p.display()))?;
                    Ok(format!(
                        "{} state saved to {} (cycle {cycles}, {size} KB)\n",
                        self.m.name(),
                        p.display()
                    ))
                } else {
                    let name = slot.unwrap().to_string();
                    let host_dirs = self.host_dirs.clone();
                    self.slots.insert(
                        name.clone(),
                        Slot {
                            data,
                            host_dirs,
                            cycles,
                        },
                    );
                    Ok(format!(
                        "{} state saved to slot {name} (cycle {cycles}, {size} KB)\n",
                        self.m.name()
                    ))
                }
            }
            "load" => {
                target()?;
                let (data, host_dirs, from) = match (path, slot) {
                    (Some(p), _) => (
                        std::fs::read(p).map_err(|e| format!("{p}: {e}"))?,
                        [None, None],
                        p.to_string(),
                    ),
                    (_, Some(name)) => {
                        let s = self.slots.get(name).ok_or(format!("no slot {name}"))?;
                        (s.data.clone(), s.host_dirs.clone(), format!("slot {name}"))
                    }
                    _ => unreachable!(),
                };
                let err = |e: state::StateError| format!("{from}: {e}");
                let kind = state::kind(&data).map_err(err)?;
                if kind == MachineKind::Bare && self.telemetry.is_some() {
                    return Err("the GUI's machine stays a C64 (bare 6510 state)".into());
                }
                let fresh = match kind {
                    MachineKind::C64 => Mach::C64(Box::new(C64::from_state(&data).map_err(err)?)),
                    MachineKind::Bare => Mach::Bare(BareMachine::from_state(&data).map_err(err)?),
                };
                // The old machine's host-directory changes go out before it is replaced.
                self.sync_host_dirs()?;
                let bps = self.m.dynm().breakpoints().to_vec();
                self.m = fresh;
                *self.m.dynm().breakpoints_mut() = bps;
                self.host_dirs = host_dirs;
                let mut out = format!("{} state loaded from {from}\n", self.m.name());
                if let Mach::C64(m) = &self.m {
                    for (i, dir) in self.host_dirs.iter().enumerate() {
                        let dev = 8 + i as u8;
                        if dir.is_none()
                            && let Some(badline_core::vdrive::Storage::Host(_)) =
                                m.vdrive(dev).map(|v| &v.dos.storage)
                        {
                            out.push_str(&format!(
                                "note: virtual drive {dev} holds a host directory from the state – \
                                 its writes stay in the machine (attach a directory with tool disk to write back)\n"
                            ));
                        }
                    }
                }
                let cpu = match &self.m {
                    Mach::C64(m) => &m.cpu,
                    Mach::Bare(m) => &m.cpu,
                };
                out.push_str(&util::regs_line(cpu));
                out.push('\n');
                Ok(out)
            }
            other => Err(format!(
                "unknown action: {other} (save, load, list or delete)"
            )),
        }
    }

    /// Write pending host-directory changes of the virtual drives back to disk.
    fn sync_host_dirs(&mut self) -> Result<String, String> {
        let Mach::C64(m) = &mut self.m else {
            return Ok(String::new());
        };
        let mut out = String::new();
        for (i, dir) in self.host_dirs.iter().enumerate() {
            if let Some(dir) = dir {
                out.push_str(&util::apply_host_changes(m, 8 + i as u8, dir)?);
            }
        }
        Ok(out)
    }

    /// Attach (or update) a virtual drive: storage from `path` (image or directory,
    /// "blank" = unformatted D64, None = keep), traps on/off (None = keep, default on).
    fn attach_vdrive(
        &mut self,
        device: u8,
        path: Option<&str>,
        write_protect: bool,
        traps: Option<bool>,
    ) -> Result<String, String> {
        use badline_core::vdrive::{Storage, VDrive, fs::Image};
        let storage = match path {
            None => None,
            Some("blank") => Some(Storage::Image {
                img: Image::blank(),
                write_protect,
                dirty: false,
            }),
            Some(p) => Some(util::vdrive_storage(
                std::path::Path::new(p),
                write_protect,
            )?),
        };
        let slot = (device - 8) as usize;
        self.sync_host_dirs()?;
        if path.is_some() {
            self.host_dirs[slot] = path
                .map(std::path::Path::new)
                .filter(|p| p.is_dir())
                .map(std::path::Path::to_path_buf);
        }
        let m = self.m.c64()?;
        if m.vdrive(device).is_none() {
            let mut v = VDrive::new(device);
            v.dos
                .set_rom(roms::load_dos(&self.roms_dir, roms::DriveModel::Ii).ok());
            m.set_vdrive(device, Some(v));
        }
        let v = m.vdrive_mut(device).unwrap();
        if let Some(st) = storage {
            v.dos.storage = st;
        }
        if let Some(t) = traps {
            v.traps = t;
        }
        Ok(match path {
            Some(p) => format!("{p} on virtual drive {device}\n"),
            None => String::new(),
        })
    }

    fn insert_disk(
        &mut self,
        device: u8,
        path: &str,
        dos: Option<&str>,
        write_protect: bool,
    ) -> Result<String, String> {
        if dos.is_none() && self.m.c64()?.vdrive(device).is_some() {
            return self.attach_vdrive(device, Some(path), write_protect, None);
        }
        let mut disk = if path == "blank" {
            badline_core::media::Disk::blank()
        } else {
            let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
            badline_core::media::Disk::from_image(&data).map_err(|e| format!("{path}: {e}"))?
        };
        disk.write_protect = write_protect;
        self.attach_drive(device, dos)?;
        self.m.c64()?.insert_disk(device, Some(disk));
        Ok(format!("{path} inserted into drive {device}\n"))
    }

    /// Headless: exchange modem data with the network around each call.
    fn pump_modem(&mut self) {
        if self.telemetry.is_some() {
            return;
        }
        if let Mach::C64(m) = &mut self.m
            && m.modem().is_some()
        {
            for n in self.net.pump(m) {
                eprintln!("{n}");
            }
        }
        self.pump_wic64();
    }

    /// Headless: answer the WiC64's requests; network answers are waited for (the
    /// machine does not run while the host works, so no C64 timeout expires).
    fn pump_wic64(&mut self) {
        if self.telemetry.is_some() {
            return;
        }
        let Mach::C64(m) = &mut self.m else { return };
        if m.bus.wic64.is_none() {
            return;
        }
        let start = std::time::Instant::now();
        loop {
            for e in self.wic.pump(m) {
                if let crate::wic64_net::Event::Network(h) = e {
                    eprintln!("wic64: {h}");
                }
            }
            if !self.wic.busy() || start.elapsed() > std::time::Duration::from_secs(60) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// `run` with a WiC64: in slices, answering its requests in between.
    fn run_with_wic64(&mut self, a: &Value) -> Result<String, String> {
        use badline_core::machine::StopReason;
        let max = a
            .get("max_cycles")
            .map(num)
            .transpose()?
            .unwrap_or(10_000_000)
            .min(MAX_RUN_CYCLES);
        let mut left = max;
        let stop = loop {
            let Mach::C64(m) = &mut self.m else {
                unreachable!()
            };
            let start = m.cpu.cycles;
            let stop = m.run(left.min(200_000));
            left = left.saturating_sub(m.cpu.cycles - start);
            self.pump_wic64();
            if stop != StopReason::CycleLimit || left == 0 {
                break stop;
            }
        };
        let m = self.m.c64()?;
        Ok(format!("stop: {stop}\n{}", util::regs_line(&m.cpu)))
    }

    fn call_tool(&mut self, name: &str, a: &Value) -> Result<String, String> {
        let res = self.call_tool_inner(name, a);
        self.after_tool(name, a);
        res
    }

    /// The agent's recording after a tool call: note new input, or restart it when
    /// the tool changed the machine otherwise.
    fn after_tool(&mut self, name: &str, a: &Value) {
        if self.agent.recording()
            && let Mach::C64(m) = &self.m
        {
            if changes_outside_input(name, a) {
                self.agent.restart(
                    m,
                    &format!("tool '{name}' changed the machine outside its input"),
                );
            } else {
                self.agent.observe(m);
            }
        }
    }

    fn call_tool_inner(&mut self, name: &str, a: &Value) -> Result<String, String> {
        let flag = |k: &str| a.get(k).and_then(Value::as_bool).unwrap_or(false);
        // Machine-specific tools first.
        if name == "run"
            && self.telemetry.is_none()
            && let Mach::C64(m) = &self.m
            && m.bus.wic64.is_some()
        {
            return self.run_with_wic64(a);
        }
        match name {
            "gui" => {
                let f = self
                    .gui
                    .as_ref()
                    .ok_or("gui: only in the GUI (badline --mcp)")?;
                return f(a.clone());
            }
            "display" => {
                let t = self
                    .telemetry
                    .as_ref()
                    .ok_or("display: only in the GUI (badline --mcp)")?;
                return serde_json::to_string_pretty(&t()).map_err(|e| e.to_string());
            }
            "machine_reset" => {
                let kind = a
                    .get("machine")
                    .and_then(Value::as_str)
                    .unwrap_or(self.m.name());
                let bps = self.m.dynm().breakpoints().to_vec();
                let mut out = String::new();
                match kind {
                    "bare" if self.telemetry.is_some() => {
                        return Err("the GUI's machine stays a C64".into());
                    }
                    "bare" => {
                        let m = match &mut self.m {
                            Mach::Bare(m) => m,
                            other => {
                                *other = Mach::Bare(new_bare());
                                out.push_str("switched to bare 6510 machine\n");
                                let Mach::Bare(m) = other else { unreachable!() };
                                m
                            }
                        };
                        if flag("clear_memory") {
                            m.bus.mem.fill(0);
                        }
                        m.cpu = badline_core::cpu::Cpu::new();
                        if flag("hardware_reset") {
                            for _ in 0..7 {
                                m.tick();
                            }
                        } else {
                            m.cpu.set_pc(0);
                        }
                    }
                    "c64" => {
                        let power_on = flag("power_on") || !matches!(self.m, Mach::C64(_));
                        if power_on {
                            self.sync_host_dirs()?;
                            self.host_dirs = [None, None];
                            // A plugged cartridge stays in (reset with the machine).
                            let cart = match &mut self.m {
                                Mach::C64(m) => m.bus.cart.take(),
                                _ => None,
                            };
                            let mut fresh = new_c64(&self.roms_dir)?;
                            if let Some(mut c) = cart {
                                c.reset(0);
                                fresh.bus.set_cartridge(Some(*c));
                            }
                            self.m = Mach::C64(fresh);
                            out.push_str("C64 powered on\n");
                        }
                        match a.get("cia").and_then(Value::as_str) {
                            None => {}
                            Some("old") => self.m.c64()?.set_cia_model(CiaModel::Old),
                            Some("new") => self.m.c64()?.set_cia_model(CiaModel::New),
                            Some(c) => return Err(format!("unknown cia model: {c} (old or new)")),
                        }
                        match a.get("sid").and_then(Value::as_str) {
                            None => {}
                            Some(v) => {
                                let model = badline_core::c64::sid::SidModel::parse(v).ok_or_else(
                                    || format!("unknown sid model: {v} (6581 or 8580)"),
                                )?;
                                self.m.c64()?.set_sid_model(model);
                            }
                        }
                        if let Some(v) = a
                            .get("preset")
                            .or_else(|| a.get("vic"))
                            .and_then(Value::as_str)
                        {
                            let model = badline_core::c64::vic::VicModel::by_name(v).ok_or_else(
                                || {
                                    format!(
                                        "unknown preset/vic: {v} (c64, c64c, c64c-early, ntsc, ntsc-old, c64c-ntsc or 6569, 8565, 8565early, 6567R8, 6567R56A, 8562)"
                                    )
                                },
                            )?;
                            self.m.c64()?.set_vic_model(model);
                            out.push_str(&format!("machine: {}\n", model.preset_label()));
                        }
                        match a.get("board").and_then(Value::as_str) {
                            None => {}
                            Some(v) => {
                                let board =
                                    badline_core::c64::sid::Board::parse(v).ok_or_else(|| {
                                        format!("unknown board: {v} (auto, 250407, 250469 or off)")
                                    })?;
                                self.m.c64()?.set_sid_board(board);
                            }
                        }
                        if let Some(on) = a.get("digiboost").and_then(Value::as_bool) {
                            self.m.c64()?.set_sid_digiboost(on);
                        }
                        if power_on {
                        } else {
                            self.m.c64()?.reset();
                            out.push_str("C64 reset (RAM kept)\n");
                        }
                        if flag("boot") {
                            let m = self.m.c64()?;
                            if !m.run_until_ready(10_000_000) {
                                return Err(format!(
                                    "no READY. after 10M cycles\n{}",
                                    m.screen_text().join("\n")
                                ));
                            }
                            out.push_str(&m.screen_text().join("\n"));
                            out.push('\n');
                        }
                    }
                    k => return Err(format!("unknown machine: {k} (c64 or bare)")),
                }
                *self.m.dynm().breakpoints_mut() = bps;
                out.push_str(&util::regs_line(self.m.dynm().cpu()));
                return Ok(out);
            }
            "audio" => {
                let m = self.m.c64()?;
                let seconds = a.get("seconds").and_then(Value::as_f64).unwrap_or(5.0);
                let rate = a.get("rate").map(num).transpose()?.unwrap_or(48_000) as u32;
                let path = a
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("/tmp/badline-audio.wav")
                    .to_string();
                m.set_audio_rate(rate);
                let mut samples = Vec::new();
                let mut left = (seconds * m.clock_hz() as f64) as u64;
                while left > 0 {
                    let n = left.min(19_656);
                    m.run_cycles(n);
                    samples.extend(m.take_audio());
                    left -= n;
                }
                m.set_audio_rate(0);
                std::fs::write(&path, crate::audio::wav_f32(&samples, rate))
                    .map_err(|e| format!("{path}: {e}"))?;
                let (peak, rms) = crate::audio::levels(&samples);
                return Ok(format!(
                    "wrote {path}: {seconds:.2} s mono {rate} Hz, peak {peak:.3}, rms {rms:.3}"
                ));
            }
            "frame_hash" => {
                let m = self.m.c64()?;
                let frames = a.get("frames").map(num).transpose()?.unwrap_or(0);
                let target = m.bus.vic.frame + frames.min(1000);
                while m.bus.vic.frame < target {
                    m.tick();
                }
                let frame = crate::testprogs::current_frame(m);
                let h = crate::fastloaders::hash(&frame);
                let mut out = format!(
                    "frame {h:016x} at cycle {} (visible {}x{}, colour indices)\n",
                    m.cpu.cycles,
                    m.bus.vic.timing().visible_w,
                    m.bus.vic.timing().visible_h
                );
                if let Some(want) = a.get("expect").and_then(Value::as_str) {
                    let want = u64::from_str_radix(want.trim(), 16)
                        .map_err(|_| format!("expect: bad hash {want:?}"))?;
                    out.push_str(if want == h { "matches\n" } else { "DIFFERS\n" });
                }
                return Ok(out);
            }
            "hashtest" => {
                // Runs on fresh machines of its own; the session machine is untouched.
                let spec = std::path::PathBuf::from(str_arg(a, "spec")?);
                let filter = a.get("filter").and_then(Value::as_str).unwrap_or("");
                let cases: Vec<crate::hashtest::Case> = crate::hashtest::load(&spec)?
                    .into_iter()
                    .filter(|c| c.name.contains(filter))
                    .collect();
                let roms = crate::roms::load(&self.roms_dir)?;
                let dos = crate::roms::load_dos(&self.roms_dir, crate::roms::DriveModel::Ii).ok();
                let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
                let results = crate::hashtest::run_all(&cases, &roms, dos.as_ref(), workers);
                let (mut ok, mut bad) = (0, 0);
                let mut out = String::new();
                for (c, r) in cases.iter().zip(results) {
                    match r {
                        Err(e) => {
                            if !e.starts_with("missing") {
                                bad += 1;
                            }
                            out.push_str(&format!("{}: {e}\n", c.name));
                        }
                        Ok(shots) => {
                            for s in shots {
                                let label = match s.want {
                                    _ if s.ok() => {
                                        ok += 1;
                                        "OK"
                                    }
                                    None => "NEW",
                                    Some(_) => {
                                        bad += 1;
                                        "DIFF"
                                    }
                                };
                                out.push_str(&format!(
                                    "{label:<5} {}@{} {:016x}{}\n",
                                    c.name,
                                    s.cycle,
                                    s.hash,
                                    match s.want {
                                        Some(w) if w != s.hash => format!(" (expected {w:016x})"),
                                        _ => String::new(),
                                    }
                                ));
                            }
                        }
                    }
                }
                out.push_str(&format!("{ok} ok, {bad} differ or failed\n"));
                return Ok(out);
            }
            "rip" => {
                let m = self.m.c64()?;
                let frames = a.get("frames").map(num).transpose()?.unwrap_or(500) as u32;
                let dir = match a.get("dir").and_then(Value::as_str) {
                    Some(d) => std::path::PathBuf::from(d),
                    None => crate::rip::next_dir(&std::env::temp_dir().join("badline-rip"), "c64"),
                };
                let opts = badline_core::c64::rip::RipOptions {
                    frames: frames.clamp(1, 50_000),
                    sid: a.get("sid").and_then(Value::as_bool).unwrap_or(true),
                    name: a
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                };
                let (r, files) = crate::rip::rip_to_dir(m, &opts, &dir)?;
                let mut out = r.summary();
                out.push_str(&format!("{} files in {}:\n", files.len(), dir.display()));
                for f in files {
                    out.push_str(&format!("  {}\n", f.display()));
                }
                return Ok(out);
            }
            "sid_state" => {
                let sid = &self.m.c64()?.bus.sid;
                let mut out = String::new();
                for (i, v) in sid.voices.iter().enumerate() {
                    out.push_str(&format!(
                        "voice {}: freq ${:04X} pw ${:03X} ctrl ${:02X} AD ${:02X} SR ${:02X} | acc ${:06X} lfsr ${:06X} out ${:03X} env ${:02X} {:?}\n",
                        i + 1,
                        v.freq,
                        v.pw,
                        v.ctrl,
                        v.ad,
                        v.sr,
                        v.acc,
                        v.lfsr,
                        v.out,
                        v.env,
                        v.state
                    ));
                }
                out.push_str(&format!(
                    "filter: fc ${:03X} res/filt ${:02X} mode/vol ${:02X} (6581 filter, 8580 bypassed until M6d); clocked to cycle {}",
                    sid.fc, sid.res_filt, sid.mode_vol, sid.time
                ));
                return Ok(out);
            }
            "vic_state" => {
                let bus = &self.m.c64()?.bus;
                let v = &bus.vic;
                let mut regs = String::new();
                for r in 0..0x2F_u8 {
                    if r % 16 == 0 {
                        regs.push_str(&format!("\n$D0{r:02X}:"));
                    }
                    regs.push_str(&format!(" {:02X}", v.peek(r)));
                }
                let sprites = format!(
                    "\nsprites: DMA {:08b} display {:08b} (bit 7..0), MCBASE {:?}, pointers {:02X?}, collisions ss {:08b} sb {:08b}",
                    v.sp_dma, v.sp_display, v.sp_mcbase, v.sprite_ptr, v.coll_ss, v.coll_sb
                );
                return Ok(format!(
                    "frame {} line {} cycle {} (RASTER {}), bad line {}, BA {}, {} state, VC={:03X} VCBASE={:03X} RC={} VMLI={}, IRQ latch {:X} mask {:X}, bank ${:04X}{sprites}{regs}",
                    v.frame,
                    v.line,
                    v.cycle,
                    v.raster_y,
                    v.bad_line,
                    if v.ba_low { "low" } else { "high" },
                    if v.display_state { "display" } else { "idle" },
                    v.vc,
                    v.vcbase,
                    v.rc,
                    v.vmli,
                    v.irq_latch,
                    v.regs[0x1A] & 0x0F,
                    bus.vic_bank()
                ));
            }
            "screen_text" => {
                let m = self.m.c64()?;
                let text = m.screen_text();
                return Ok(format!(
                    "screen ${:04X}:\n{}",
                    m.screen_address(),
                    text.join("\n")
                ));
            }
            "type_text" => {
                let text = str_arg(a, "text")?;
                let max = a
                    .get("max_cycles")
                    .map(num)
                    .transpose()?
                    .unwrap_or(20_000_000);
                let m = self.m.c64()?;
                let max = max.min(MAX_RUN_CYCLES);
                // Visible typing (feedback 2026-12-08): queue the keys at `cps` and
                // return – the machine types them as it runs (the GUI at once, the
                // headless server during later `run` calls).
                if a.get("realtime").and_then(Value::as_bool) == Some(true) {
                    let cps = a
                        .get("cps")
                        .map(num)
                        .transpose()?
                        .unwrap_or(12)
                        .clamp(1, 30);
                    let per = m.clock_hz() as u64 / cps;
                    let n = text.chars().count();
                    m.type_keys(&text);
                    if let Some(t) = &mut m.typer {
                        let min = badline_core::c64::input::TYPE_HOLD as u64;
                        t.hold = (per / 2).max(min) as u32;
                        t.gap = (per - per / 2).max(min) as u32;
                    }
                    return Ok(format!(
                        "typing {n} character(s) in real time at {cps}/s (≈{:.1} s); keys from \
                         `keys` or more typing wait behind them",
                        n as f64 / cps as f64
                    ));
                }
                match a.get("mode").and_then(Value::as_str).unwrap_or("matrix") {
                    "matrix" => {
                        if !m.type_text(&text, max) {
                            return Err("typing did not finish within max_cycles".into());
                        }
                    }
                    "buffer" => {
                        if !m.type_text_buffered(&text, max) {
                            return Err("keyboard buffer not consumed in time (is the program reading keys via the KERNAL?)".into());
                        }
                    }
                    other => return Err(format!("unknown mode: {other} (matrix or buffer)")),
                }
                let settle = a
                    .get("settle_cycles")
                    .map(num)
                    .transpose()?
                    .unwrap_or(200_000);
                m.run_cycles(settle.min(MAX_RUN_CYCLES));
                return Ok(m.screen_text().join("\n"));
            }
            "load_file" => {
                // A medium inside a zip/7z (`game.zip`, `game.zip/disk2.d64`) is extracted first.
                let path = crate::archive::resolve(
                    std::path::Path::new(&str_arg(a, "path")?),
                    &crate::archive::MEDIA_EXT,
                )?
                .to_string_lossy()
                .into_owned();
                let addr = opt_addr(a, "address")?;
                let is_prg = path.to_ascii_lowercase().ends_with(".prg");
                let mut out = String::new();
                // The agent's memory per game (#109): identify the medium like the GUI.
                if !path.to_ascii_lowercase().ends_with(".sid")
                    && let Ok(data) = std::fs::read(&path)
                {
                    let name = std::path::Path::new(&path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let medium = crate::medium::identify(&name, &data, None);
                    let game = crate::agent::Game::load(
                        &crate::coach::memory_dir(),
                        &medium.fingerprint,
                        &medium.name,
                    );
                    if self.agent.set_game(Some(game)) {
                        out.push_str(&format!(
                            "agent: {} known from earlier sessions – rules restored (agent memory)\n",
                            medium.name
                        ));
                    }
                }
                if path.to_ascii_lowercase().ends_with(".sid") {
                    let m = self.m.c64()?;
                    let data = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
                    let tune = badline_core::c64::psid::SidTune::parse(&data)?;
                    let song = a.get("song").map(num).transpose()?.unwrap_or(0) as u16;
                    // NTSC-only tunes switch a PAL machine to the NTSC preset (#141 S2):
                    // reset so the KERNAL sets its timers up for 60 Hz.
                    let mut switched = String::new();
                    if tune.ntsc_only() && !m.bus.vic.model.is_ntsc() {
                        let vic = badline_core::c64::vic::VicModel::Mos6567R8;
                        m.set_vic_model(vic);
                        m.reset();
                        if !m.run_until_ready(10_000_000) {
                            return Err("no READY. after the switch to NTSC".into());
                        }
                        switched = format!(
                            "tune is NTSC-only: machine switched to {} and reset\n",
                            vic.preset_label()
                        );
                    }
                    let driver = m.start_sid_tune(&tune, song)?;
                    return Ok(switched
                        + &format!(
                            "{} \"{}\" by {} ({}), {} songs (start {}), load ${:04X}-${:04X}, init ${:04X}, play ${:04X}; driver at ${driver:04X}, running – use `audio` to record",
                            if tune.rsid { "RSID" } else { "PSID" },
                            tune.name,
                            tune.author,
                            tune.released,
                            tune.songs,
                            tune.start_song,
                            tune.load,
                            tune.end() - 1,
                            tune.init,
                            tune.play
                        ));
                }
                let lower = path.to_ascii_lowercase();
                if lower.ends_with(".tap") {
                    let m = self.m.c64()?;
                    let data = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
                    let tap = badline_core::media::tap::Tap::parse(&data)?;
                    m.insert_tape(Some(&tap));
                    let mut out = format!(
                        "tape inserted: TAP v{}, {} pulses, {:.0} s\n",
                        tap.version,
                        tap.pulses.len(),
                        tap.cycles() as f64 / tap.clock_hz() as f64
                    );
                    if flag("run") {
                        m.autoload_tape(MAX_RUN_CYCLES)?;
                        out.push_str(
                            "typed LOAD, pressed PLAY; the loader runs (use `run`, `screenshot`)\n",
                        );
                    }
                    out.push_str(&tape_state(m));
                    return Ok(out);
                }
                if lower.ends_with(".crt") {
                    let m = self.m.c64()?;
                    let cart = util::load_cartridge(std::path::Path::new(&path))?;
                    let desc = format!("{} cartridge \"{}\"", cart.kind.name(), cart.name);
                    m.bus.set_cartridge(Some(cart));
                    // Plugging a cartridge in means switching off and on: a reset with
                    // a previous program's RAM can leave a cartridge in garbage
                    // (feedback 2026-12-08). power_on=false keeps the old reset.
                    let how = if a.get("power_on").and_then(Value::as_bool) != Some(false) {
                        self.sync_host_dirs()?;
                        self.host_dirs = [None, None];
                        let fresh = cold_start(self.m.c64()?);
                        self.m = Mach::C64(fresh);
                        "machine powered on"
                    } else {
                        m.reset();
                        "machine reset (RAM kept)"
                    };
                    return Ok(out
                        + &format!(
                            "{desc} plugged in, {how} – use `run`, then `screenshot`; `cart` eject=true pulls it\n"
                        ));
                }
                if lower.ends_with(".t64") {
                    let m = self.m.c64()?;
                    let entry = a.get("entry").map(num).transpose()?.unwrap_or(0) as usize;
                    let (prg, list) = util::t64_entry(std::path::Path::new(&path), entry)?;
                    let (start, end) = m.load_prg(&prg)?;
                    out.push_str(&list);
                    out.push_str(&format!(
                        "injected entry {entry} at ${start:04X}-${:04X} (BASIC pointers set)\n",
                        end.wrapping_sub(1)
                    ));
                    if flag("run") {
                        let cmd = if start == 0x0801 {
                            "RUN\n".to_string()
                        } else {
                            format!("SYS{start}\n")
                        };
                        if !m.type_text_buffered(&cmd, 20_000_000) {
                            return Err("RUN not consumed – is BASIC at READY.?".into());
                        }
                        out.push_str(&format!("typed {}", cmd));
                    }
                    out.push_str(&util::regs_line(&m.cpu));
                    return Ok(out);
                }
                if lower.ends_with(".d64")
                    || lower.ends_with(".g64")
                    || lower.ends_with(".scp")
                    || lower.ends_with(".p64")
                    || lower.ends_with(".nib")
                    || lower.ends_with(".nbz")
                {
                    let device = a.get("device").map(num).transpose()?.unwrap_or(8) as u8;
                    let mut out = self.insert_disk(device, &path, None, false)?;
                    if flag("run") {
                        self.m.c64()?.autoload(device, MAX_RUN_CYCLES)?;
                        out.push_str("loaded with LOAD\"*\",8,1 and typed RUN\n");
                    }
                    return Ok(out);
                }
                if let (Mach::C64(m), true, None) = (&mut self.m, is_prg, addr) {
                    let data = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
                    let (start, end) = m.load_prg(&data)?;
                    out.push_str(&format!(
                        "loaded ${start:04X}-${:04X} (BASIC pointers set)\n",
                        end.wrapping_sub(1)
                    ));
                    if flag("run") {
                        if !m.type_text_buffered("RUN\n", 20_000_000) {
                            return Err("RUN not consumed – is BASIC at READY.?".into());
                        }
                        out.push_str("typed RUN\n");
                    }
                } else {
                    let m = self.m.dynm();
                    let (load, len) = util::load_file(m, &path, addr)?;
                    out.push_str(&format!("loaded {len} bytes at ${load:04X}\n"));
                }
                if let Some(pc) = opt_addr(a, "pc")? {
                    self.m.dynm().cpu_mut().set_pc(pc);
                }
                out.push_str(&util::regs_line(self.m.dynm().cpu()));
                return Ok(out);
            }
            "debug" => {
                let m = self.m.c64()?;
                return debug_tool(&mut self.dbg, m, a);
            }
            "agent" => {
                let m = self.m.c64()?;
                return crate::agent::tool(&mut self.agent, m, a);
            }
            "cart" => {
                let m = self.m.c64()?;
                if flag("eject") {
                    m.bus.set_cartridge(None);
                    m.reset();
                    return Ok("cartridge pulled out, machine reset\n".into());
                }
                let mut out = String::new();
                if flag("freeze") {
                    if !m.bus.freeze_cart() {
                        return Err("no cartridge with a freeze button plugged in (or the Retro Replay's NoFreeze bit is set)".into());
                    }
                    out.push_str("freeze button pressed\n");
                }
                if let Some(path) = a.get("save").and_then(Value::as_str) {
                    let path = std::path::Path::new(path);
                    if path.exists() && !flag("overwrite") {
                        return Err(format!(
                            "{} exists – pick a new file or pass overwrite=true",
                            path.display()
                        ));
                    }
                    out.push_str(&util::save_cart(m, path)?);
                }
                m.bus.settle_cart();
                out.push_str(&match &m.bus.cart {
                    Some(c) => format!(
                        "{} cartridge \"{}\": {} banks, bank {}, GAME {} EXROM {}{}\n",
                        c.kind.name(),
                        c.name,
                        c.banks(),
                        c.bank,
                        if c.game { "high" } else { "low" },
                        if c.exrom { "high" } else { "low" },
                        if c.dirty() {
                            ", flash modified (unsaved)"
                        } else {
                            ""
                        }
                    ),
                    None => "no cartridge\n".into(),
                });
                return Ok(out);
            }
            "state" => return self.state_tool(a),
            "modem" => {
                use badline_core::c64::modem::Interface;
                let m = self.m.c64()?;
                if let Some(i) = a.get("interface").and_then(Value::as_str) {
                    let iface = match i {
                        "off" => None,
                        o => Some(Interface::from_name(o).ok_or_else(|| {
                            format!(
                                "unknown interface {o} (off, userport, swiftlink, swiftlink-df)"
                            )
                        })?),
                    };
                    m.set_modem(iface);
                    self.net.reset();
                }
                let m = self.m.c64()?;
                return Ok(match m.modem() {
                    None => "no modem\n".into(),
                    Some(md) => {
                        let link = match (&self.net.link, self.telemetry.is_some()) {
                            (_, true) => "network: handled by the GUI".to_string(),
                            (crate::modem_net::Link::Idle, _) => "on hook".into(),
                            (crate::modem_net::Link::Dialing(n), _) => format!("dialing {n}"),
                            (crate::modem_net::Link::Connected(n), _) => format!(
                                "connected to {n} ({} bytes sent, {} received)",
                                self.net.bytes.0, self.net.bytes.1
                            ),
                        };
                        format!(
                            "modem: {} at {} baud, carrier {}, {link}\n",
                            md.iface.name(),
                            md.baud,
                            if md.carrier() { "on" } else { "off" }
                        )
                    }
                });
            }
            "wic64" => {
                let m = self.m.c64()?;
                if let Some(on) = a.get("plug").and_then(Value::as_bool) {
                    if on && m.modem().is_some_and(|md| md.iface.acia_page().is_none()) {
                        return Err(
                            "the user port holds the modem (modem interface=off first)".into()
                        );
                    }
                    m.set_wic64(on);
                    self.wic.reset();
                }
                if let Some(t) = a.get("token").and_then(Value::as_str) {
                    self.wic.settings.token = t.to_string();
                }
                let m = self.m.c64()?;
                let Some(w) = &m.bus.wic64 else {
                    return Ok("no WiC64\n".into());
                };
                let s = &self.wic.settings;
                return Ok(format!(
                    "WiC64 on the user port: MAC {}, server {}, GMT offset {} s, {}; {} bytes to the module, {} from it{}\n",
                    s.mac_string(),
                    s.server,
                    s.gmt_offset,
                    if w.active() {
                        "transfer running"
                    } else {
                        "idle"
                    },
                    w.received,
                    w.sent,
                    match (&self.wic.host, self.telemetry.is_some()) {
                        (_, true) => "; network: handled by the GUI".to_string(),
                        (Some(h), _) => format!("; last host {h}"),
                        (None, _) => String::new(),
                    }
                ));
            }
            "tape" => {
                use badline_core::c64::datasette::{Button, TapeConfig};
                let m = self.m.c64()?;
                let mut out = String::new();
                if flag("eject") {
                    m.insert_tape(None);
                    out.push_str("tape ejected\n");
                }
                if flag("blank") {
                    m.insert_tape(Some(&badline_core::media::tap::Tap::blank()));
                    out.push_str("blank tape inserted\n");
                }
                if let Some(v) = a.get("ideal").and_then(Value::as_bool) {
                    m.set_tape_config(if v {
                        TapeConfig::ideal()
                    } else {
                        TapeConfig::default()
                    });
                }
                if flag("rewind_start") {
                    m.tape_rewind_to_start();
                }
                if let Some(b) = a.get("press").and_then(Value::as_str) {
                    let b = match b {
                        "play" => Button::Play,
                        "record" => Button::Record,
                        "stop" => Button::Stop,
                        "ffwd" => Button::FastForward,
                        "rewind" => Button::Rewind,
                        o => {
                            return Err(format!(
                                "unknown key {o} (play, record, stop, ffwd, rewind)"
                            ));
                        }
                    };
                    if b != Button::Stop && !m.bus.tape.inserted() {
                        return Err("no tape inserted (load_file .tap or blank=true)".into());
                    }
                    m.tape_press(b);
                }
                if let Some(path) = a.get("save").and_then(Value::as_str) {
                    let path = std::path::Path::new(path);
                    if path.exists() && !flag("overwrite") {
                        return Err(format!(
                            "{} exists – pick a new file or pass overwrite=true",
                            path.display()
                        ));
                    }
                    let tap = m.tape_image().ok_or("no tape inserted")?;
                    std::fs::write(path, tap.to_bytes())
                        .map_err(|e| format!("{}: {e}", path.display()))?;
                    m.bus.tape.modified = false;
                    out.push_str(&format!(
                        "saved {} ({} pulses)\n",
                        path.display(),
                        tap.pulses.len()
                    ));
                }
                out.push_str(&tape_state(m));
                return Ok(out);
            }
            "keys" => {
                let m = self.m.c64()?;
                let names = |k: &str| -> Result<Vec<Key>, String> {
                    a.get(k)
                        .and_then(Value::as_array)
                        .map(|v| {
                            v.iter()
                                .map(|n| {
                                    let n = n.as_str().unwrap_or("");
                                    key_by_name(n).ok_or_else(|| format!("unknown key: {n}"))
                                })
                                .collect()
                        })
                        .unwrap_or(Ok(Vec::new()))
                };
                if flag("release_all") {
                    m.bus.input.release_all();
                    m.typer = None;
                }
                for k in names("release")? {
                    m.bus.input.set_key(k, false);
                }
                for k in names("press")? {
                    m.bus.input.set_key(k, true);
                }
                if let Some(r) = a.get("restore").and_then(Value::as_bool) {
                    m.bus.input.restore = r;
                }
                let tap = names("tap")?;
                if !tap.is_empty() {
                    let hold = a
                        .get("hold_cycles")
                        .map(num)
                        .transpose()?
                        .unwrap_or(40_000)
                        .min(MAX_RUN_CYCLES);
                    for &k in &tap {
                        m.bus.input.set_key(k, true);
                    }
                    self.agent.observe(m);
                    m.run_cycles(hold);
                    for &k in &tap {
                        m.bus.input.set_key(k, false);
                    }
                    self.agent.observe(m);
                    m.run_cycles(hold);
                }
                let held: Vec<String> = m
                    .bus
                    .input
                    .matrix
                    .iter()
                    .enumerate()
                    .flat_map(|(col, &rows)| {
                        (0..8)
                            .filter(move |r| rows & (1 << r) != 0)
                            .map(move |row| format!("{col}/{row}"))
                    })
                    .collect();
                return Ok(format!(
                    "held (col/row): [{}]{}\n{}",
                    held.join(", "),
                    if m.bus.input.restore { ", RESTORE" } else { "" },
                    util::regs_line(&m.cpu)
                ));
            }
            "joystick" => {
                let m = self.m.c64()?;
                let port = a.get("port").map(num).transpose()?.unwrap_or(2);
                let mut bits = 0;
                for (k, b) in [
                    ("up", JOY_UP),
                    ("down", JOY_DOWN),
                    ("left", JOY_LEFT),
                    ("right", JOY_RIGHT),
                    ("fire", JOY_FIRE),
                ] {
                    if flag(k) {
                        bits |= b;
                    }
                }
                match port {
                    1 => m.bus.input.joy1 = bits,
                    2 => m.bus.input.joy2 = bits,
                    p => return Err(format!("joystick port must be 1 or 2, got {p}")),
                }
                if let Some(c) = a.get("cycles").map(num).transpose()? {
                    self.agent.observe(m);
                    m.run_cycles(c.min(MAX_RUN_CYCLES));
                    if flag("release") {
                        if port == 1 {
                            m.bus.input.joy1 = 0;
                        } else {
                            m.bus.input.joy2 = 0;
                        }
                    }
                }
                return Ok(format!(
                    "joy1=${:02X} joy2=${:02X} (bits: up=1 down=2 left=4 right=8 fire=16)",
                    m.bus.input.joy1, m.bus.input.joy2
                ));
            }
            "port_device" => {
                let m = self.m.c64()?;
                let port = a.get("port").map(num).transpose()?.unwrap_or(1);
                if !(1..=2).contains(&port) {
                    return Err("port must be 1 or 2".into());
                }
                let i = port as usize - 1;
                let b = |k: &str| a.get(k).and_then(Value::as_bool);
                let n = |k: &str| a.get(k).map(num).transpose();
                let cur = m.port_device(i);
                let dev = match a.get("device").and_then(Value::as_str) {
                    Some("none") => PotDevice::None,
                    Some("paddles") => match cur {
                        PotDevice::Paddles { .. } => cur,
                        _ => PotDevice::Paddles {
                            pos: [128; 2],
                            fire: [false; 2],
                        },
                    },
                    Some("mouse") => match cur {
                        PotDevice::Mouse1351 { .. } => cur,
                        _ => PotDevice::Mouse1351 {
                            x: 0,
                            y: 0,
                            left: false,
                            right: false,
                        },
                    },
                    Some("koala") => match cur {
                        PotDevice::Koala { .. } => cur,
                        _ => PotDevice::Koala {
                            x: 128,
                            y: 128,
                            left: false,
                            right: false,
                        },
                    },
                    Some("buttons") => match cur {
                        PotDevice::Buttons { .. } => cur,
                        _ => PotDevice::Buttons {
                            pressed: [false; 2],
                        },
                    },
                    Some(d) => {
                        return Err(format!(
                            "device must be none, paddles, mouse, koala or buttons, got {d}"
                        ));
                    }
                    None => cur,
                };
                let dev = match dev {
                    PotDevice::None => PotDevice::None,
                    PotDevice::Paddles { mut pos, mut fire } => {
                        for (k, key) in ["a", "b"].iter().enumerate() {
                            if let Some(v) = n(key)? {
                                pos[k] = v.min(255) as u8;
                            }
                            if let Some(f) = b(&format!("fire_{key}")) {
                                fire[k] = f;
                            }
                        }
                        PotDevice::Paddles { pos, fire }
                    }
                    PotDevice::Mouse1351 {
                        mut x,
                        mut y,
                        mut left,
                        mut right,
                    } => {
                        let d = |k: &str| -> Result<i64, String> {
                            Ok(a.get(k).and_then(Value::as_i64).unwrap_or(0))
                        };
                        x = x.wrapping_add(d("dx")? as u16);
                        y = y.wrapping_add(d("dy")? as u16);
                        left = b("left").unwrap_or(left);
                        right = b("right").unwrap_or(right);
                        PotDevice::Mouse1351 { x, y, left, right }
                    }
                    PotDevice::Koala {
                        mut x,
                        mut y,
                        mut left,
                        mut right,
                    } => {
                        if let Some(v) = n("x")? {
                            x = v.min(255) as u8;
                        }
                        if let Some(v) = n("y")? {
                            y = v.min(255) as u8;
                        }
                        left = b("left").unwrap_or(left);
                        right = b("right").unwrap_or(right);
                        PotDevice::Koala { x, y, left, right }
                    }
                    PotDevice::Buttons { mut pressed } => {
                        pressed[0] = b("button2").unwrap_or(pressed[0]);
                        pressed[1] = b("button3").unwrap_or(pressed[1]);
                        PotDevice::Buttons { pressed }
                    }
                };
                m.set_port_device(i, dev);
                if let Some(c) = a.get("cycles").map(num).transpose()? {
                    self.agent.observe(m);
                    m.run_cycles(c.min(MAX_RUN_CYCLES));
                }
                return Ok(format!(
                    "port {port}: {:?}; SID POTX=${:02X} POTY=${:02X} (ports selected by CIA1 PA6/PA7)",
                    m.port_device(i),
                    m.bus.sid.peek(0x19, m.bus.now),
                    m.bus.sid.peek(0x1A, m.bus.now)
                ));
            }
            "lightpen" => {
                let m = self.m.c64()?;
                if flag("remove") {
                    m.set_lightpen(None);
                } else {
                    let mut p = m.lightpen().unwrap_or(LightPen::new(0, 0));
                    let t = m.bus.vic.timing();
                    let crop = screenshot::Crop::for_timing(
                        a.get("crop").and_then(Value::as_str).unwrap_or("visible"),
                        t,
                    )?;
                    let scale = a.get("scale").map(num).transpose()?.unwrap_or(2).max(1);
                    let x = a.get("x").map(num).transpose()?;
                    let y = a.get("y").map(num).transpose()?;
                    if x.is_none() != y.is_none() {
                        return Err("give both x and y".into());
                    }
                    if let (Some(x), Some(y)) = (x, y) {
                        let (x, y) = ((x / scale) as usize, (y / scale) as usize);
                        if x >= crop.w || y >= crop.h {
                            return Err(format!(
                                "({x}, {y}) outside the {}x{} crop (after scale {scale})",
                                crop.w, crop.h
                            ));
                        }
                        p.x = ((crop.x + x) % t.fb_width) as u16;
                        p.y = ((crop.y + y) % t.lines as usize) as u16;
                    } else if m.lightpen().is_none() {
                        return Err("no pen on the screen yet: give x and y".into());
                    }
                    if let Some(k) = a.get("kind").and_then(Value::as_str) {
                        p.kind = PenKind::by_name(k).ok_or_else(|| {
                            format!(
                                "kind must be up, left, none, potx, poty, datel, magnum, \
                                 stack or inkwell, got {k}"
                            )
                        })?;
                    }
                    if let Some(b) = a.get("button").and_then(Value::as_bool) {
                        p.button = b;
                    }
                    if let Some(b) = a.get("button2").and_then(Value::as_bool) {
                        p.button2 = b;
                    }
                    if let Some(l) = a.get("min_luma").map(num).transpose()? {
                        p.min_luma = l.min(32) as u8;
                    }
                    m.set_lightpen(Some(p));
                }
                if let Some(c) = a.get("cycles").map(num).transpose()? {
                    self.agent.observe(m);
                    m.run_cycles(c.min(MAX_RUN_CYCLES));
                }
                let v = &m.bus.vic;
                let pen = match m.lightpen() {
                    Some(p) => format!(
                        "pen at raw ({}, {}) = sprite X ${:03X}, line {}, button {:?} {}, min_luma {}",
                        p.x,
                        p.y,
                        v.timing().x_of_col(p.x as usize),
                        p.y,
                        p.kind,
                        if p.button { "pressed" } else { "released" },
                        p.min_luma
                    ),
                    None => "no pen".into(),
                };
                return Ok(format!(
                    "{pen}; $D013=${:02X} $D014=${:02X} ILP={}",
                    v.peek(0x13),
                    v.peek(0x14),
                    v.peek(0x19) >> 3 & 1
                ));
            }
            "disk" => {
                let device = a.get("device").map(num).transpose()?.unwrap_or(8) as u8;
                if !(8..=9).contains(&device) {
                    return Err("device must be 8 or 9".into());
                }
                let mut out = String::new();
                let resolved = a
                    .get("path")
                    .and_then(Value::as_str)
                    .map(|p| {
                        crate::archive::resolve(
                            std::path::Path::new(p),
                            &["d64", "g64", "scp", "p64", "nib", "nbz"],
                        )
                    })
                    .transpose()?
                    .map(|p| p.to_string_lossy().into_owned());
                let path = resolved.as_deref();
                let traps = a.get("traps").and_then(Value::as_bool);
                let want_vdrive = flag("vdrive")
                    || path.is_some_and(|p| std::path::Path::new(p).is_dir())
                    || (traps.is_some() && self.m.c64()?.vdrive(device).is_some());
                if flag("remove_drive") {
                    self.sync_host_dirs()?;
                    self.host_dirs[(device - 8) as usize] = None;
                    let m = self.m.c64()?;
                    m.set_drive(device, None);
                    m.set_vdrive(device, None);
                    out.push_str(&format!("drive {device} removed\n"));
                } else if want_vdrive {
                    out.push_str(&self.attach_vdrive(
                        device,
                        path,
                        flag("write_protect"),
                        traps,
                    )?);
                } else if flag("eject") && self.m.c64()?.vdrive(device).is_some() {
                    self.sync_host_dirs()?;
                    self.host_dirs[(device - 8) as usize] = None;
                    if let Some(v) = self.m.c64()?.vdrive_mut(device) {
                        v.dos.storage = badline_core::vdrive::Storage::Empty;
                    }
                    out.push_str("disk ejected\n");
                } else if let Some(path) = path {
                    let dos = a.get("dos").and_then(Value::as_str);
                    out.push_str(&self.insert_disk(device, path, dos, flag("write_protect"))?);
                } else if flag("eject") {
                    self.m.c64()?.insert_disk(device, None);
                    out.push_str("disk ejected\n");
                } else if let Some(dos) = a.get("dos").and_then(Value::as_str) {
                    self.attach_drive(device, Some(dos))?;
                }
                if ["rpm", "wobble", "noise", "seed"]
                    .iter()
                    .any(|k| a.get(*k).is_some())
                {
                    let m = self.m.c64()?;
                    let Some(mut cfg) = m.drive(device).map(|d| d.bus.mech.config()) else {
                        return Err(format!("no drive {device} attached"));
                    };
                    if let Some(rpm) = a.get("rpm").and_then(Value::as_f64) {
                        if !(250.0..=350.0).contains(&rpm) {
                            return Err("rpm must be within 250..350".into());
                        }
                        cfg.rpm_centi = (rpm * 100.0).round() as u32;
                    }
                    if let Some(w) = a.get("wobble").and_then(Value::as_bool) {
                        cfg.wobble = w;
                    }
                    if let Some(n) = a.get("noise").and_then(Value::as_bool) {
                        cfg.noise = n;
                    }
                    if let Some(seed) = a.get("seed").map(num).transpose()? {
                        cfg.seed = seed;
                    }
                    m.set_drive_config(device, cfg);
                }
                if let Some(path) = a.get("save").and_then(Value::as_str) {
                    let path = std::path::Path::new(path);
                    if path.exists() && !flag("overwrite") {
                        return Err(format!(
                            "{} exists – pick a new file or pass overwrite=true",
                            path.display()
                        ));
                    }
                    let m = self.m.c64()?;
                    if m.vdrive(device).is_some() {
                        out.push_str(&util::save_vdrive_disk(m, device, path)?);
                    } else {
                        out.push_str(&util::save_disk(m, device, path)?);
                    }
                }
                if flag("autoload") {
                    self.m.c64()?.autoload(device, MAX_RUN_CYCLES)?;
                    out.push_str("LOAD\"*\",8,1 done, typed RUN\n");
                }
                let m = self.m.c64()?;
                m.sync_drives();
                for dev in 8..=9u8 {
                    if let Some(v) = m.vdrive(dev) {
                        out.push_str(&format!(
                            "drive {dev}: virtual drive, {}{}, KERNAL traps {}, status \"{}\"\n",
                            v.dos.storage.describe(),
                            match &self.host_dirs[(dev - 8) as usize] {
                                Some(p) => format!(" at {}", p.display()),
                                None => String::new(),
                            },
                            if v.traps { "on" } else { "off" },
                            v.dos.status_text()
                        ));
                        continue;
                    }
                    match m.drive(dev) {
                        None => out.push_str(&format!("drive {dev}: not attached\n")),
                        Some(d) => out.push_str(&format!(
                            "drive {dev}: {}, head track {}{}, motor {} ({:.2} RPM; set {:.2}, wobble {}, noise {}), LED {}, PC ${:04X}\n",
                            match d.bus.mech.disk.as_deref() {
                                None => "no disk",
                                Some(k) if k.write_protect => "disk inserted (write-protected)",
                                Some(_) => "disk inserted",
                            },
                            d.bus.mech.half_track / 2 + 1,
                            if d.bus.mech.half_track % 2 == 1 { ".5" } else { "" },
                            if d.motor() { "on" } else { "off" },
                            d.bus.mech.rpm(),
                            d.bus.mech.config().rpm_centi as f64 / 100.0,
                            if d.bus.mech.config().wobble { "on" } else { "off" },
                            if d.bus.mech.config().noise { "on" } else { "off" },
                            if d.led() { "on" } else { "off" },
                            d.cpu.pc
                        )),
                    }
                }
                return Ok(out);
            }
            "read_memory" => {
                let addr = addr_arg(a, "address")?;
                let len = a
                    .get("length")
                    .map(num)
                    .transpose()?
                    .unwrap_or(16)
                    .clamp(1, 4096) as usize;
                let view = a.get("view").and_then(Value::as_str).unwrap_or("cpu");
                if let Some(dev) = view.strip_prefix("drive") {
                    let dev: u8 = dev.parse().map_err(|_| format!("bad view {view}"))?;
                    let m = self.m.c64()?;
                    m.sync_drives();
                    let d = m.drive(dev).ok_or(format!("no drive {dev} attached"))?;
                    return Ok(util::hex_dump(|x| d.bus.peek(x), addr, len));
                }
                let raw = view == "ram";
                return Ok(match &self.m {
                    Mach::C64(m) if raw => util::hex_dump(|x| m.bus.ram[x as usize], addr, len),
                    Mach::C64(m) => util::hex_dump(|x| m.peek(x), addr, len),
                    Mach::Bare(m) => util::hex_dump(|x| m.peek(x), addr, len),
                });
            }
            _ => {}
        }
        let m = self.m.dynm();
        match name {
            "write_memory" => {
                let addr = addr_arg(a, "address")?;
                let bytes = util::parse_hex_bytes(&str_arg(a, "hex")?)?;
                for (i, b) in bytes.iter().enumerate() {
                    m.poke(addr.wrapping_add(i as u16), *b);
                }
                Ok(format!("wrote {} bytes at ${addr:04X}", bytes.len()))
            }
            "get_registers" => Ok(util::regs_line(m.cpu())),
            "set_registers" => {
                let cpu = m.cpu_mut();
                for (k, dst) in [
                    ("a", &mut cpu.a),
                    ("x", &mut cpu.x),
                    ("y", &mut cpu.y),
                    ("s", &mut cpu.s),
                    ("p", &mut cpu.p),
                ] {
                    if let Some(v) = a.get(k) {
                        *dst = u8::try_from(num(v)?).map_err(|_| format!("{k} out of range"))?;
                    }
                }
                if let Some(pc) = opt_addr(a, "pc")? {
                    cpu.set_pc(pc);
                }
                for (k, dst) in [
                    ("irq", &mut cpu.irq),
                    ("nmi", &mut cpu.nmi),
                    ("rdy", &mut cpu.rdy),
                ] {
                    if let Some(v) = a.get(k).and_then(Value::as_bool) {
                        *dst = v;
                    }
                }
                Ok(util::regs_line(m.cpu()))
            }
            "step" => {
                let count = a
                    .get("count")
                    .map(num)
                    .transpose()?
                    .unwrap_or(1)
                    .clamp(1, MAX_STEP);
                let cycles = a.get("cycles").and_then(Value::as_bool).unwrap_or(false);
                let mut out = String::new();
                for i in 0..count {
                    let pc = m.cpu().pc;
                    if (i as usize) < MAX_TRACE_LINES
                        && (cycles || m.cpu().at_instruction_boundary())
                    {
                        let (text, _) = util::disasm_at(m, pc);
                        out.push_str(&format!(
                            "{pc:04X}  {text:<24} {}\n",
                            util::regs_line(m.cpu())
                        ));
                    }
                    if cycles {
                        m.tick();
                    } else {
                        m.step();
                    }
                    if m.cpu().is_jammed() {
                        out.push_str("CPU jammed\n");
                        break;
                    }
                }
                out.push_str(&format!("=> {}", util::regs_line(m.cpu())));
                Ok(out)
            }
            "run" => {
                let max = a
                    .get("max_cycles")
                    .map(num)
                    .transpose()?
                    .unwrap_or(10_000_000)
                    .min(MAX_RUN_CYCLES);
                let stop = m.run(max);
                Ok(format!("stop: {stop}\n{}", util::regs_line(m.cpu())))
            }
            "breakpoints" => {
                if a.get("clear").and_then(Value::as_bool).unwrap_or(false) {
                    m.breakpoints_mut().clear();
                }
                for v in a.get("add").and_then(Value::as_array).into_iter().flatten() {
                    let addr = addr_value(v)?;
                    if !m.breakpoints().contains(&addr) {
                        m.breakpoints_mut().push(addr);
                    }
                }
                for v in a
                    .get("remove")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let addr = addr_value(v)?;
                    m.breakpoints_mut().retain(|b| *b != addr);
                }
                let list: Vec<String> = m
                    .breakpoints()
                    .iter()
                    .map(|b| format!("${b:04X}"))
                    .collect();
                Ok(format!("breakpoints: [{}]", list.join(", ")))
            }
            "disassemble" => {
                let mut pc = opt_addr(a, "address")?.unwrap_or(m.cpu().pc);
                let count = a
                    .get("count")
                    .map(num)
                    .transpose()?
                    .unwrap_or(10)
                    .clamp(1, 500);
                let mut out = String::new();
                for _ in 0..count {
                    let (text, len) = disasm::disassemble(pc, |x| m.peek(x));
                    out.push_str(&format!(".C:{pc:04x}  {text}\n"));
                    pc = pc.wrapping_add(len);
                }
                Ok(out)
            }
            _ => Err(format!("unknown tool: {name}")),
        }
    }
}

/// A `load_file` tool call in an MCP request body: the file's path and the T64
/// entry (the GUI identifies the medium like its own opens, #132/#109).
pub fn load_file_call(body: &str) -> Option<(PathBuf, Option<usize>)> {
    let v: Value = serde_json::from_str(body).ok()?;
    if v.get("method").and_then(Value::as_str) != Some("tools/call") {
        return None;
    }
    let params = v.get("params")?;
    if params.get("name").and_then(Value::as_str) != Some("load_file") {
        return None;
    }
    let args = params.get("arguments")?;
    let path = args.get("path").and_then(Value::as_str)?;
    let entry = args
        .get("entry")
        .and_then(Value::as_u64)
        .map(|e| e as usize);
    Some((PathBuf::from(path), entry))
}

/// The `song` argument of a `load_file` call (0 = the tune's start song).
pub fn load_file_song(body: &str) -> u16 {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    v.pointer("/params/arguments/song")
        .and_then(Value::as_u64)
        .map_or(0, |s| s.min(u16::MAX as u64) as u16)
}

/// An `agent` tool call in an MCP request body: `(request id, arguments)` – the GUI
/// answers some of them itself (#109: study questions on a worker thread, `play`
/// as a hand over).
pub fn agent_call(body: &str) -> Option<(Value, Value)> {
    let v: Value = serde_json::from_str(body).ok()?;
    if v.get("method").and_then(Value::as_str) != Some("tools/call") {
        return None;
    }
    let params = v.get("params")?;
    if params.get("name").and_then(Value::as_str) != Some("agent") {
        return None;
    }
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    Some((v.get("id").cloned().unwrap_or(Value::Null), args))
}

/// The response to a `tools/call` with this result (MCP content array, or an error).
pub fn tool_response(id: Value, r: Result<Value, String>, session: &str) -> HttpResponse {
    let result = match r {
        Ok(c) => json!({"content":c}),
        Err(e) => json!({"content":[{"type":"text","text":e}],"isError":true}),
    };
    json_response(&json!({"jsonrpc":"2.0","id":id,"result":result}), 200)
        .with_header(header("Mcp-Session-Id", session))
}

fn json_response(v: &Value, status: u16) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(v.to_string())
        .with_status_code(status)
        .with_header(header("Content-Type", "application/json"))
}

/// The `debug` tool (#134).
fn debug_tool(
    d: &mut badline_core::c64::debug::Debugger,
    m: &mut C64,
    a: &Value,
) -> Result<String, String> {
    use badline_core::c64::debug::Kind;
    let action = a.get("action").and_then(Value::as_str).unwrap_or("list");
    let id = || -> Result<u32, String> {
        a.get("id")
            .and_then(Value::as_u64)
            .map(|v| v as u32)
            .ok_or_else(|| "id missing".to_string())
    };
    let max = a
        .get("max_cycles")
        .map(num)
        .transpose()?
        .unwrap_or(10_000_000)
        .min(MAX_RUN_CYCLES);
    if let Some(n) = a.get("history_len").and_then(Value::as_u64) {
        d.history_len = n.min(1_000_000) as usize;
    }
    let stopped = |stop: badline_core::c64::debug::Stop, m: &C64| {
        let (text, _) = disasm::disassemble(m.cpu.pc, |x| m.peek(x));
        format!(
            "stop: {}\nnext: {text}\n{}",
            stop.describe(),
            util::regs_line(&m.cpu)
        )
    };
    let mut out = String::new();
    match action {
        "add" => {
            let kind = a
                .get("kind")
                .and_then(Value::as_str)
                .map(|k| Kind::from_name(k).ok_or(format!("unknown kind '{k}'")))
                .transpose()?
                .unwrap_or(Kind::Exec);
            let from = opt_addr(a, "from")?
                .or(opt_addr(a, "address")?)
                .ok_or("address (or from) missing")?;
            let to = opt_addr(a, "to")?.unwrap_or(from);
            let new = d.add(kind, from, to, a.get("cond").and_then(Value::as_str))?;
            let b = d.get_mut(new).expect("just added");
            b.ignore = a.get("ignore").and_then(Value::as_u64).unwrap_or(0) as u32;
            b.temporary = a.get("once").and_then(Value::as_bool).unwrap_or(false);
            out += &format!("added #{new}\n");
        }
        "remove" => {
            let id = id()?;
            if !d.remove(id) {
                return Err(format!("no breakpoint #{id}"));
            }
        }
        "enable" | "disable" => {
            let id = id()?;
            d.get_mut(id).ok_or(format!("no breakpoint #{id}"))?.enabled = action == "enable";
        }
        "clear" => d.clear(),
        "run" => return Ok(stopped(d.run(m, max), m)),
        "step_into" => {
            let n = a
                .get("count")
                .map(num)
                .transpose()?
                .unwrap_or(1)
                .clamp(1, MAX_STEP);
            return Ok(stopped(d.step_into(m, n), m));
        }
        "step_over" => return Ok(stopped(d.step_over(m, max), m)),
        "step_out" => return Ok(stopped(d.step_out(m, max), m)),
        "history" => {
            let n = a
                .get("count")
                .map(num)
                .transpose()?
                .unwrap_or(40)
                .clamp(1, 1000) as usize;
            let len = d.history().len();
            for e in d.history().skip(len.saturating_sub(n)) {
                out += &e.line();
                out.push('\n');
            }
            if len == 0 {
                out += "history empty (it records while the debugger runs)\n";
            }
            return Ok(out);
        }
        "profile_start" => {
            d.set_profiling(true);
            return Ok("profiling on (counts while the debugger runs: debug run/step)".into());
        }
        "profile_stop" => {
            d.set_profiling(false);
            return Ok("profiling off".into());
        }
        "profile" => {
            let Some(p) = d.profile() else {
                return Err("profiling is off – action profile_start first".into());
            };
            let total: u64 = p.iter().map(|c| c[1]).sum();
            let n = a
                .get("count")
                .map(num)
                .transpose()?
                .unwrap_or(20)
                .clamp(1, 500) as usize;
            out += &format!("{total} cycles profiled; top {n} instructions by cycles:\n");
            for (addr, execs, cycles) in d.profile_top(n) {
                let (text, _) = disasm::disassemble(addr, |x| m.peek(x));
                out += &format!(
                    "${addr:04X}  {text:<24} {execs:>10}× {cycles:>12} cyc {:5.1} %\n",
                    cycles as f64 * 100.0 / total.max(1) as f64
                );
            }
            return Ok(out);
        }
        "list" => {}
        other => return Err(format!("unknown action '{other}'")),
    }
    if d.breaks().is_empty() {
        out += "no debugger breakpoints";
    }
    for b in d.breaks() {
        out += &b.describe();
        out.push('\n');
    }
    Ok(out)
}

/// Whether a tool call changes the machine in ways a session recording (inputs only)
/// cannot replay – the agent's recording restarts after it.
fn changes_outside_input(name: &str, a: &Value) -> bool {
    match name {
        "display" | "screenshot" | "screen_text" | "read_memory" | "vic_state" | "sid_state"
        | "get_registers" | "disassemble" | "frame_hash" | "hashtest" | "rip" | "breakpoints"
        | "run" | "step" | "debug" | "joystick" | "keys" | "port_device" | "lightpen" | "agent"
        | "audio" => false,
        "state" => a.get("action").and_then(Value::as_str) == Some("load"),
        _ => true,
    }
}

fn num(v: &Value) -> Result<u64, String> {
    match v {
        Value::Number(n) => n.as_u64().ok_or_else(|| format!("invalid number: {n}")),
        Value::String(s) => util::parse_num(s).map(u64::from),
        _ => Err(format!("expected number, got {v}")),
    }
}

fn addr_value(v: &Value) -> Result<u16, String> {
    u16::try_from(num(v)?).map_err(|_| format!("address out of range: {v}"))
}

fn opt_addr(a: &Value, k: &str) -> Result<Option<u16>, String> {
    a.get(k)
        .filter(|v| !v.is_null())
        .map(addr_value)
        .transpose()
}

fn addr_arg(a: &Value, k: &str) -> Result<u16, String> {
    opt_addr(a, k)?.ok_or_else(|| format!("missing argument: {k}"))
}

fn str_arg(a: &Value, k: &str) -> Result<String, String> {
    a.get(k)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("missing argument: {k}"))
}

/// One-line datasette state.
fn tape_state(m: &C64) -> String {
    let t = &m.bus.tape;
    if !t.inserted() {
        return "datasette: no tape\n".into();
    }
    format!(
        "datasette: key {}, motor line {}, motor {}, position {:.1}/{:.1} s, counter {:03}{}\n",
        t.button().name(),
        if t.motor_line() { "on" } else { "off" },
        if t.motor_running() {
            "turning"
        } else {
            "stopped"
        },
        t.seconds(),
        t.length_seconds(),
        t.counter(),
        if t.unsaved() {
            ", recorded (unsaved)"
        } else {
            ""
        }
    )
}

fn tool_list(gui: bool) -> Value {
    let mut tools = all_tools();
    if gui {
        tools.as_array_mut().unwrap().push(json!(
            {"name":"display","description":"GUI display output telemetry: strategy (vrr2, lock2, lock2+bfi1, lock4+scan2, mode100/2, cadence, blend), target and measured display rate, VRR, display interval and jitter, real flip times (presentation feedback), emulation speed deviation (the pitch follows it unless keep_pitch), audio buffer fill, deadline margin, late frames and slips, black frame insertion.",
             "inputSchema":{"type":"object","properties":{}}}
        ));
        tools.as_array_mut().unwrap().push(json!(
            {"name":"gui","description":"The window's own actions (badline --mcp), without simulated keys – for shows and automation. Any of: hotkey = an action id as in the [hotkeys] config (e.g. cycle_crt, scope, hitboxes, inspector, agent_panel, fullscreen, record, save_replay, degauss, mini_player, music_visuals, next_tune, pause, warp, screenshot); menu = a tab (media, music, machine, video, audio, input, states, system) or open/close; inspector = cpu, memory, graphics, cheats or close; crt = off, 1084s, tv, pvm, soft; rewind_seconds = rewind that much emulated time (2.5× real time, runs in the background); agent = start, stop, hand_back, take_over, panel, close_panel; fullscreen, scope, spectrum, hitboxes, visuals, mini_player, status_line = true/false; notice = a text shown in the picture; video = start, stop or mark (a video like the record hotkey into the screenshot folder; video_window = true records the window as shown – menus, panels, CRT look – false the C64 picture alone, default from the VIDEO tab; mark writes the current recording time and label into <video>.marks.txt). Several keys in one call run in alphabetical key order – make separate calls when the order matters.",
             "inputSchema":{"type":"object","properties":{
                "hotkey":{"type":"string"},"menu":{"type":"string"},"inspector":{"type":"string"},"crt":{"type":"string"},
                "rewind_seconds":{"type":"number"},"agent":{"type":"string","enum":["start","stop","hand_back","take_over","panel","close_panel"]},
                "fullscreen":{"type":"boolean"},"scope":{"type":"boolean"},"spectrum":{"type":"boolean"},"hitboxes":{"type":"boolean"},
                "visuals":{"type":"boolean"},"mini_player":{"type":"boolean"},"status_line":{"type":"boolean"},"notice":{"type":"string"},
                "video":{"type":"string","enum":["start","stop","mark"]},"video_window":{"type":"boolean"},"label":{"type":"string"}}}}
        ));
    }
    tools
}

fn all_tools() -> Value {
    let addr =
        json!({"type": ["string", "integer"], "description": "Address: $C000, 0xC000 or decimal"});
    json!([
        {"name":"machine_reset","description":"Reset or switch the machine (breakpoints are kept). machine: 'c64' (default if ROMs present) or 'bare'. C64: reset button (RAM kept), power_on=true for a cold start, boot=true runs to READY. and returns the screen. Bare: CPU registers cleared, PC=$0000; clear_memory; hardware_reset runs the 7-cycle reset sequence via $FFFC.",
         "inputSchema":{"type":"object","properties":{"machine":{"type":"string","enum":["c64","bare"]},"cia":{"type":"string","enum":["old","new"],"description":"C64 CIA revision: old 6526 (default) or new 6526A/8521"},"sid":{"type":"string","enum":["6581","8580"],"description":"SID chip revision: 6581 (default at power-on) or 8580"},"preset":{"type":"string","enum":["c64","c64c","c64c-early","ntsc","ntsc-old","c64c-ntsc"],"description":"Machine preset: c64 = PAL 6569 (default at power-on), c64c = PAL 8565, c64c-early = early 8565 without grey dot, ntsc = 6567R8 (65 cycles × 263 lines, 1.0227 MHz, 60 Hz TOD), ntsc-old = 6567R56A (64 × 262), c64c-ntsc = 8562. Sets VIC-II, system clock and mains frequency; use with power_on (+ boot) for a clean start"},"vic":{"type":"string","enum":["6569","8565","8565early","6567R8","6567R56A","8562"],"description":"VIC-II chip (same effect as the matching preset): 8565/8562 show the grey dot on color writes and latch the light pen X one lower"},"board":{"type":"string","enum":["auto","250407","250469","off"],"description":"Board audio output stage: auto (default; 6581 → 250407, 8580 → 250469) or off (chip output, AC coupled only)"},"digiboost":{"type":"boolean","description":"8580 digi boost (mixer DC hardware mod: $D418 sample playback audible); default off"},"power_on":{"type":"boolean"},"boot":{"type":"boolean"},"clear_memory":{"type":"boolean"},"hardware_reset":{"type":"boolean"}}}},
        {"name":"load_file","description":"Load a binary, .prg, .t64, .tap, .crt, .sid, .d64, .g64, .scp, .p64, .nib or .nbz from the local filesystem. A .tap goes into the datasette at its start; run=true types LOAD, presses PLAY and returns once the load runs (turbo loaders included; plain KERNAL tapes get RUN typed) – tool tape for keys/state. A .crt cartridge is plugged in and the machine switched off and on (same chips, RAM power-on pattern, drives empty; power_on=false only resets with RAM kept); it stays in across machine_reset power_on; tool cart shows/ejects it. A .t64 entry (`entry`, 0-based, default 0; the listing is returned) is injected like a .prg, run=true types RUN or SYS. On the C64 a .prg without address is loaded like LOAD\"…\",8,1 into RAM with BASIC pointers set; run=true then types RUN (BASIC must be at READY.). A .d64/.g64/.scp/.p64 goes into drive `device` (default 8, attached on demand); run=true loads the first file with LOAD\"*\",8,1 over the serial bus and types RUN. A .sid (PSID/RSID) is loaded and started with a small player driver (song = 1-based, default the file's start song; machine booted to READY.; a tune flagged NTSC-only switches a PAL machine to the ntsc preset and resets it). A zip/7z holding exactly one medium, or `archive.zip/member` for one of several, is extracted first. Optionally set PC.",
         "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"address":addr,"pc":addr,"run":{"type":"boolean"},"song":{"type":"integer"},"entry":{"type":"integer"},"device":{"type":"integer","enum":[8,9]},"power_on":{"type":"boolean","description":".crt only: switch off and on (default true)"}},"required":["path"]}},
        {"name":"cart","description":"C64 expansion-port cartridge: shows the plugged cartridge (type, banks, current bank, GAME/EXROM lines, unsaved flash changes); save=path writes EasyFlash/Retro Replay flash contents as a CRT (overwrite=true to replace an existing file, e.g. the loaded image); eject=true pulls it out and resets; freeze=true presses the freeze button (Retro Replay, Nordic Replay, Action Replay, Final Cartridge III – run cycles afterwards to see the freezer menu). Plug one in with load_file(.crt).",
         "inputSchema":{"type":"object","properties":{"eject":{"type":"boolean"},"freeze":{"type":"boolean"},"save":{"type":"string"},"overwrite":{"type":"boolean"}}}},
        {"name":"modem","description":"C64 modem (#77): interface = off | userport (RS-232 on the user port, KERNAL OPEN 2,2 / terminal programs, 300-2400 baud, the rate follows the program's AT) | swiftlink (6551 ACIA at $DE00, NMI, up to 38400) | swiftlink-df ($DF00). Hayes commands: ATDT host:port opens a TCP/telnet connection (port 23 if missing), +++ / ATH hang up. Data flows between tool calls (run cycles to let it arrive). Returns interface, rate, carrier and the connection.",
         "inputSchema":{"type":"object","properties":{"interface":{"type":"string","enum":["off","userport","swiftlink","swiftlink-df"]}}}},
        {"name":"wic64","description":"C64 WiC64 (#61): the WiFi module on the user port. plug=true/false plugs it in or pulls it (not together with a user-port modem); token sets the security token appended to %mac (portal identity). Programs then reach the network over HTTP and TCP (headless: the emulation waits for each network answer). Returns MAC, server, time zone, transfer state and the last host.",
         "inputSchema":{"type":"object","properties":{"plug":{"type":"boolean"},"token":{"type":"string"}}}},
        {"name":"tape","description":"C64 datasette (C2N): press = play | record | stop | ffwd | rewind (keys are interlocked, stop releases); blank=true inserts an empty tape (for SAVE with record), eject=true removes the tape, rewind_start=true winds back to the start at once; save=path writes the tape incl. recordings as TAP v1 (overwrite=true for an existing file); ideal=true/false switches the motor ramps and wow & flutter off/on (default on). Always returns key, motor, position/length and counter. Insert an image with load_file(.tap).",
         "inputSchema":{"type":"object","properties":{"press":{"type":"string","enum":["play","record","stop","ffwd","rewind"]},"blank":{"type":"boolean"},"eject":{"type":"boolean"},"rewind_start":{"type":"boolean"},"save":{"type":"string"},"overwrite":{"type":"boolean"},"ideal":{"type":"boolean"}}}},
        {"name":"audio","description":"C64: run `seconds` (default 5) and record the SID output as a mono 16-bit WAV at `rate` Hz (default 48000) to `path` (default /tmp/badline-audio.wav); returns peak/RMS level.",
         "inputSchema":{"type":"object","properties":{"seconds":{"type":"number"},"rate":{"type":"integer"},"path":{"type":"string"}}}},
        {"name":"frame_hash","description":"C64: hash (FNV-1a over the colour indices) of the visible frame – the value frame-hash specs and `badline hashtest` compare. frames=N runs N frames first; expect=<hex> says whether it matches. Handy to pin a picture in a regression test without storing the PNG.",
         "inputSchema":{"type":"object","properties":{"frames":{"type":"integer"},"expect":{"type":"string","description":"Expected hash, 16 hex digits"}}}},
        {"name":"hashtest","description":"Run a frame-hash spec file (lines `<name> | <file> | <cycle> | <hash or -> [| options]`, see `badline hashtest --help`; the bundled ones are crates/badline-cli/tests/hashtests/*.txt) on fresh machines of its own – the session machine is untouched – and report each shot: OK, DIFF (with the expected hash) or NEW (no hash yet). filter = substring of the case names.",
         "inputSchema":{"type":"object","properties":{"spec":{"type":"string"},"filter":{"type":"string"}},"required":["spec"]}},
        {"name":"rip","description":"C64 asset ripper: watches the running program for `frames` frames (default 500 = 10 s PAL; the machine itself is not advanced – it works on a copy) and writes what the VIC-II shows and the SID plays into `dir` (default a fresh $TMP/badline-rip/rip-c64-NNNN): character sets (PNG sheet + PRG), bitmaps (PNG + Koala .koa or hires PRG), sprite shapes (sheet PNG + raw 64-byte blocks), and the music as a PSID (`music.sid`; play routine found from the SID writes, init = generated stub restoring zero page, SID registers and timer). sid=false skips the music; name sets the PSID title. Returns a summary and the file list.",
         "inputSchema":{"type":"object","properties":{"frames":{"type":"integer"},"dir":{"type":"string"},"sid":{"type":"boolean"},"name":{"type":"string"}}}},
        {"name":"sid_state","description":"C64: SID registers and internals per voice (accumulator, noise LFSR, waveform output, envelope value/state) plus filter registers.",
         "inputSchema":{"type":"object","properties":{}}},
        {"name":"screenshot","description":"C64: PNG of the VIC-II output (Colodore palette). Default: last complete frame, crop 'visible' (PAL 384x272, NTSC 384x247 incl. border), scale 2. crop 'full' = raw frame incl. blanking (PAL 504x312, NTSC 520x263), 'window' = 320x200. frames=N runs N more frames first; live=true shows the frame being drawn; path also writes the PNG to disk.",
         "inputSchema":{"type":"object","properties":{"crop":{"type":"string","enum":["visible","full","window"]},"scale":{"type":"integer","minimum":1,"maximum":8},"frames":{"type":"integer"},"live":{"type":"boolean"},"path":{"type":"string"}}}},
        {"name":"vic_state","description":"C64: VIC-II internals (raster line/cycle, bad line, BA, display/idle state, VC/RC/VMLI, IRQ, sprite DMA/display/MCBASE/pointers/collisions) and registers $D000-$D02E.",
         "inputSchema":{"type":"object","properties":{}}},
        {"name":"screen_text","description":"C64: the 40x25 text screen as ASCII (screen codes decoded, reverse video ignored).",
         "inputSchema":{"type":"object","properties":{}}},
        {"name":"type_text","description":"C64: type text ('\\n' or a newline = RETURN; letters of either case type the unshifted key), run until done plus settle_cycles (default 200000), return the screen. mode 'matrix' (default) presses keys in the keyboard matrix (~80k cycles per key, works with any program scanning the keyboard); 'buffer' fills the KERNAL keyboard buffer directly (fast, KERNAL input only). realtime=true (matrix): queue the keys at cps characters per second (default 12, 1-30) and return at once – the machine types them while it runs (visible in the GUI with --mcp; headless during later run calls).",
         "inputSchema":{"type":"object","properties":{"text":{"type":"string"},"mode":{"type":"string","enum":["matrix","buffer"]},"max_cycles":{"type":["string","integer"]},"settle_cycles":{"type":["string","integer"]},"realtime":{"type":"boolean"},"cps":{"type":"integer"}},"required":["text"]}},
        {"name":"keys","description":"C64 keyboard matrix: press/release keys (held until released), or tap (press, run hold_cycles (default 40000), release, run hold_cycles again). Names: A-Z, 0-9, + - . : @ , * ; = /, RETURN, SPACE, DEL, HOME, LSHIFT, RSHIFT, CTRL, CBM, RUNSTOP, F1 F3 F5 F7, CRSR_DOWN, CRSR_RIGHT, POUND, UP_ARROW, LEFT_ARROW. restore=true/false holds RESTORE (NMI). Returns held keys.",
         "inputSchema":{"type":"object","properties":{"press":{"type":"array","items":{"type":"string"}},"release":{"type":"array","items":{"type":"string"}},"tap":{"type":"array","items":{"type":"string"}},"hold_cycles":{"type":["string","integer"]},"release_all":{"type":"boolean"},"restore":{"type":"boolean"}}}},
        {"name":"joystick","description":"C64 joystick state for port 1 or 2 (default 2); directions not given are released. Optionally run `cycles`, then release=true lets go.",
         "inputSchema":{"type":"object","properties":{"port":{"type":"integer","enum":[1,2]},"up":{"type":"boolean"},"down":{"type":"boolean"},"left":{"type":"boolean"},"right":{"type":"boolean"},"fire":{"type":"boolean"},"cycles":{"type":["string","integer"]},"release":{"type":"boolean"}}}},
        {"name":"port_device","description":"C64 POT devices in control port 1 or 2 (joysticks stay connected in parallel): device 'none', 'paddles' (a/b = positions 0-255, fire_a/fire_b = buttons on joystick Left/Right), 'mouse' (Commodore 1351 proportional mode: dx/dy move it in mouse steps, left = fire, right = Up), 'koala' (Koala Pad: absolute x/y 0-255, left/right buttons) or 'buttons' (joystick extra buttons: button2 = POTX, button3 = POTY; pressed reads 0). Fields not given keep their value; without `device` the current one is updated. The SID sees the POT lines of the ports CIA1 PA6 (port 1) / PA7 (port 2) select, one 512-cycle period late. Optionally runs `cycles`. Returns the device and POTX/POTY.",
         "inputSchema":{"type":"object","properties":{"port":{"type":"integer","enum":[1,2]},"device":{"type":"string","enum":["none","paddles","mouse","koala","buttons"]},"button2":{"type":"boolean"},"button3":{"type":"boolean"},"a":{"type":"integer"},"b":{"type":"integer"},"fire_a":{"type":"boolean"},"fire_b":{"type":"boolean"},"dx":{"type":"integer"},"dy":{"type":"integer"},"x":{"type":"integer"},"y":{"type":"integer"},"left":{"type":"boolean"},"right":{"type":"boolean"},"cycles":{"type":["string","integer"]}}}},
        {"name":"lightpen","description":"C64 light pen in control port 1: hold it at (x, y) in screenshot coordinates (same crop and scale as `screenshot`, defaults 'visible' and 2). It fires when the beam draws that pixel with luma level >= min_luma (0..32, default 8 = any color but black; 0 = always, like x64sc), latching $D013 = X/2, $D014 = line once per frame. kind: button wired to joystick 'up' (default), 'left', 'none', a POT line of port 1 ('potx'/'poty': pressed = count 0), or a device kind measured on x64sc 3.10: 'datel' (button Left, reports X+20 px / 5 lines up), 'magnum' (Magnum Light Phaser: trigger POTY, X+30 px / 10 lines up), 'stack' (Stack Light Rifle: trigger Left, X+20 px), 'inkwell' (button Left + button2 POTY, X+20 px); button=true/false presses it, button2 the Inkwell's second button. Fields not given keep their value; remove=true takes the pen away. Optionally runs `cycles`. Returns the pen and $D013/$D014/ILP.",
         "inputSchema":{"type":"object","properties":{"x":{"type":"integer"},"y":{"type":"integer"},"crop":{"type":"string","enum":["visible","full","window"]},"scale":{"type":"integer"},"kind":{"type":"string","enum":["up","left","none","potx","poty","datel","magnum","stack","inkwell"]},"button":{"type":"boolean"},"button2":{"type":"boolean"},"min_luma":{"type":"integer"},"remove":{"type":"boolean"},"cycles":{"type":["string","integer"]}}}},
        {"name":"write_memory","description":"Write bytes (hex string, e.g. 'A9 01 8D 00 04') through the CPU view (C64: RAM under ROMs, I/O registers when banked in).",
         "inputSchema":{"type":"object","properties":{"address":addr,"hex":{"type":"string"}},"required":["address","hex"]}},
        {"name":"read_memory","description":"Hex dump of memory (VICE monitor style), up to 4096 bytes. view: 'cpu' (default, current banking incl. ROM/I/O), 'ram' (C64: underlying RAM), 'drive8'/'drive9' (1541 CPU view: RAM, VIAs, DOS ROM).",
         "inputSchema":{"type":"object","properties":{"address":addr,"length":{"type":["string","integer"]},"view":{"type":"string","enum":["cpu","ram","drive8","drive9"]}},"required":["address"]}},
        {"name":"disk","description":"C64 disk drives (devices 8/9): true-drive 1541 emulation or a virtual drive. vdrive=true (or a directory as path) attaches a virtual drive instead: DOS simulated at IEC byte level on a D64 (G64/SCP/P64 decoded to sectors) or a host directory (PRG/SEQ/USR files, written back after every call), KERNAL LOAD/SAVE trapped (instant) unless traps=false; no fast loaders. True drive: path = insert a .d64/.g64/.scp/.p64 (attaches a drive and boots its DOS if needed; path \"blank\" = unformatted disk; write_protect=true covers the notch); save = write the disk incl. everything the drive wrote to a new file (.d64 if every sector decodes cleanly, else .g64, or .scp/.p64 for the exact flux, .nib/.nbz for raw track reads; existing files only with overwrite=true); eject=true removes the disk; remove_drive=true unplugs the drive; dos 'ii' (1541-II, default) or 'original' attaches with that ROM; autoload=true types LOAD\"*\",<device>,1, waits for it and types RUN (programs that start themselves are fine). Mechanics: rpm (250-350, default 300), wobble/noise (seeded speed wobble and read noise, both on by default), seed. Always returns the drive state (disk, head track, motor, LED, drive PC).",
         "inputSchema":{"type":"object","properties":{"device":{"type":"integer","enum":[8,9]},"path":{"type":"string"},"eject":{"type":"boolean"},"remove_drive":{"type":"boolean"},"dos":{"type":"string","enum":["ii","original"]},"autoload":{"type":"boolean"},"write_protect":{"type":"boolean"},"save":{"type":"string"},"overwrite":{"type":"boolean"},"rpm":{"type":"number"},"wobble":{"type":"boolean"},"noise":{"type":"boolean"},"seed":{"type":"integer"},"vdrive":{"type":"boolean"},"traps":{"type":"boolean"}}}},
        {"name":"state","description":"Savestates: action 'save' writes the whole machine (C64 incl. ROMs, RAM, all chips, drives with their disks, cartridge incl. flash, tape, virtual drives; or the bare 6510) to a .bls file (`path`, overwrite=true to replace) or a named in-memory slot (`slot`, lost when the server stops); 'load' restores one (the machine kind comes from the state, breakpoints are kept); 'list' (default) shows the slots; 'delete' drops a slot. Saving never changes the running machine; a loaded state continues bit-identically.",
         "inputSchema":{"type":"object","properties":{"action":{"type":"string","enum":["save","load","list","delete"]},"path":{"type":"string"},"slot":{"type":"string"},"overwrite":{"type":"boolean"}}}},
        {"name":"get_registers","description":"CPU registers, flags and cycle counter.",
         "inputSchema":{"type":"object","properties":{}}},
        {"name":"set_registers","description":"Set CPU registers (a,x,y,s,p,pc) and input lines (irq,nmi,rdy booleans; irq/nmi true = asserted). Setting pc puts the CPU at an instruction boundary.",
         "inputSchema":{"type":"object","properties":{"a":addr,"x":addr,"y":addr,"s":addr,"p":addr,"pc":addr,"irq":{"type":"boolean"},"nmi":{"type":"boolean"},"rdy":{"type":"boolean"}}}},
        {"name":"step","description":"Execute `count` instructions (or single cycles with cycles=true) and return a trace (max 200 lines).",
         "inputSchema":{"type":"object","properties":{"count":{"type":["string","integer"]},"cycles":{"type":"boolean"}}}},
        {"name":"run","description":"Run until breakpoint, trap (jump/branch to self), JAM, or max_cycles (default 10M).",
         "inputSchema":{"type":"object","properties":{"max_cycles":{"type":["string","integer"]}}}},
        {"name":"debug","description":"C64 debugger (#134). action: 'list' (default) shows the breakpoints; 'add' sets one: kind = exec | read | write | access | raster, address (or from/to for a range; raster: line numbers), cond = condition (A X Y S P PC, LINE, CYC, flags N V B D I Z C, [addr] = memory byte, $hex %bin decimal, == != < > <= >= & | + - * && || ! ( ) – e.g. 'A == $20 && [$D012] > 100'), ignore = matches to skip, once = remove after the first stop; 'remove'/'enable'/'disable' with id; 'clear' removes all; 'run' runs until one hits (watchpoints stop after the accessing instruction, raster at the next instruction boundary; also trap/JAM/max_cycles, default 10M); 'step_into' (count), 'step_over' (a JSR runs until it returns), 'step_out' (until the current subroutine/handler returns) – all stop at breakpoints too; 'history' shows the last `count` (default 40, max 1000) instructions the debugger executed with cycle, raster line/cycle and registers (history_len sets how many are kept, default 10000); 'profile_start'/'profile_stop' switch the profiler (executions and cycles per instruction address while the debugger runs), 'profile' lists the top `count` (default 20) addresses by cycles. Runs under the debugger decode accesses per instruction and are slower than `run`; the plain `breakpoints`/`run` tools are separate.",
         "inputSchema":{"type":"object","properties":{"action":{"type":"string","enum":["list","add","remove","enable","disable","clear","run","step_into","step_over","step_out","history","profile_start","profile_stop","profile"]},"kind":{"type":"string","enum":["exec","read","write","access","raster"]},"address":addr,"from":addr,"to":addr,"cond":{"type":"string"},"ignore":{"type":"integer"},"once":{"type":"boolean"},"id":{"type":"integer"},"count":{"type":["string","integer"]},"max_cycles":{"type":["string","integer"]},"history_len":{"type":"integer"}}}},
        {"name":"agent","description":"AI agent (#109): learns a game from a recorded play session and plays it with rules that run every frame (real time; the model only writes and revises them). action: 'status' (default); 'record' starts recording the session at the current state (inputs from joystick/keys/port_device/lightpen and play are noted per cycle; tools that change the machine otherwise – write_memory, load_file, machine_reset, state load … – restart the recording); 'record_stop' drops it. Questions about the recording (frame numbers count from its start, 50 per second): 'motion' (top, agent_too) = RAM bytes that move with a joystick axis (player position; lag = frames until the move); 'counters' (top, max_changes) = bytes that rarely fall (lives, energy, time) or only rise (score) with their history; 'timeline' (address, max) = a byte's changes; 'ram' (frame, address, length) = RAM at a frame; 'inputs_when' (cond over [addr] only, port) = what the player pressed in frames where cond held. Rules: 'rules' shows them, 'set_rules' (rules = text, one per line: `name: <condition> => joy2 left+fire key SPACE hold N rest N`; condition as in debug incl. * / >> <<, abs/min/max, loops any|all|count(i, from, to, cond) and best(i, from, to, cond, key) = the i with the smallest key where cond holds (-1 none), and [addr]@n = that byte n frames ago (1-50, address from numbers and loop variables; only in rules); first rule to claim a joystick axis wins, fire/keys add up, hold = frames pressed after firing, rest = frames released afterwards (taps fire); the action `follow` instead plays the path: `walk: 1 => follow`). 'path' builds the player's way from the recording: place = expression for where in the game the player is (stage, scroll position, …: e.g. '[$43D] * 65536 + [$22] * 256 + [$21]'), port, during (only frames where it holds), lives (frames just before a fall of it are dropped: cut, default 100), from/to (frame range); a follow rule then presses, wherever the game is, what the player pressed at that place (by place, not by time; rules above it override it; at a place the player never was it plays on in time to the end of that stretch of the path, then leaves the joystick to the rules below it; a fresh follower starts at the nearest place; give it a condition that keeps it off title and menu screens); without place it shows the current path. 'deaths' (lives = expression, default the remembered one, place = default the path's, before = frames shown, max, port) = every fall of lives in the recording: how often per place, who played (player/agent), the inputs before each; 'look' (frame) = picture of a recorded frame (see what killed it). 'watch' replays a stretch of the recording on a copy (the game keeps running) under the debugger: kind = write (default) | read | access | exec, address (or from/to for a range), cond (as in debug), frame (start, default the last frames), frames (default 250), max (hits shown, default 6), before (instructions shown before each hit) – which code changes, reads or runs there, with registers: e.g. what decrements the lives byte shows the game's own death check. 'search' tries held moves where the rules fail, on copies in warp: start (recorded frame, default now = the running rules as they are – pick one shortly before a death), moves (default rules, right, up+right, none, up, left, up+left, right+fire; 'rules' = let the rules play those frames – wait for the right moment), lengths (frames, e.g. [4,8,14,20,30,40]), depth (moves per sequence, default 3), beam (default 6), after (frames the rules play on before judging, default 150), score (progress expression, default remembered), lives (a fall = dead); alive beats dead, then score; the best candidates are replayed the way the follow rule will play them once appended, the first that lives through its stretch and beats the rules alone is appended to the path (follow rules play it at its places from then on; apply=false only reports). 'play' (frames, default 250) runs the game with the rules in control and returns the screen (in the GUI's agent mode: hands control to the rules in real time instead). 'practice' tries rule sets on machine copies in warp on worker threads: variants (array of rule texts, default the current rules; each is a WHOLE rule set, \"\" = the current rules as a baseline; patch=true instead applies each on top of the current rules: a rule with a current rule's name replaces it in place, new names go first), starts (omit = now, a count = evenly spread over the recording as it is now – later calls pick other frames, so the result lists the frames to pass again – or frame numbers), repeats (1-8, default 1: each start also 1 s, 2 s … later – one start says little in a chaotic game; reports min/max and, per variant, on how many starts it beat variant 1), frames (default 1500), score (expression: value at the end minus at the start, e.g. '[$FE] * 1000 + [$FC]'; default = the remembered score), until (stop condition, e.g. game over), cores; calls estimated beyond ~45 s are refused (MCP clients time out) unless long=true. Memory per game (when the program on the machine is known): 'memory' shows the notes, score expression and rules kept from earlier sessions (rules are restored when the game starts and saved on every set_rules); 'remember' (append = text added to the end of the notes – the safe way to add a finding; notes = full replacement text, at most 8 KiB: RAM map, how the game works, what worked – refused when it would drop more than half of longer notes unless force=true; score = the score expression for practice; lives = an expression that falls on every lost life: default for deaths, and the agent host reports each fall) saves them; the path is kept too.",
         "inputSchema":{"type":"object","properties":{"action":{"type":"string","enum":["status","record","record_stop","motion","counters","timeline","ram","inputs_when","rules","set_rules","play","practice","path","search","deaths","look","watch","memory","remember"]},"kind":{"type":"string","enum":["write","read","access","exec"]},"moves":{"type":"array","items":{"type":"string"}},"lengths":{"type":"array","items":{"type":"integer"}},"depth":{"type":"integer"},"beam":{"type":"integer"},"after":{"type":"integer"},"start":{"type":"integer"},"apply":{"type":"boolean"},"before":{"type":"integer"},"place":{"type":"string"},"during":{"type":"string"},"lives":{"type":"string"},"cut":{"type":"integer"},"from":{"type":["string","integer"]},"to":{"type":["string","integer"]},"notes":{"type":"string"},"append":{"type":"string"},"force":{"type":"boolean"},"repeats":{"type":"integer"},"patch":{"type":"boolean"},"long":{"type":"boolean"},"top":{"type":"integer"},"agent_too":{"type":"boolean"},"max_changes":{"type":"integer"},"address":{"type":["string","integer"]},"max":{"type":"integer"},"frame":{"type":"integer"},"length":{"type":"integer"},"cond":{"type":"string"},"port":{"type":"integer","enum":[1,2]},"rules":{"type":"string"},"frames":{"type":"integer"},"variants":{"type":"array","items":{"type":"string"}},"starts":{"type":["integer","array"]},"score":{"type":"string"},"until":{"type":"string"},"cores":{"type":"integer"}}}},
        {"name":"breakpoints","description":"Add/remove/clear PC breakpoints; returns the list.",
         "inputSchema":{"type":"object","properties":{"add":{"type":"array","items":addr},"remove":{"type":"array","items":addr},"clear":{"type":"boolean"}}}},
        {"name":"disassemble","description":"Disassemble `count` instructions from address (default PC).",
         "inputSchema":{"type":"object","properties":{"address":addr,"count":{"type":["string","integer"]}}}}
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cartridge loaded over MCP starts from a switched-off machine: RAM left by a
    /// previous program is gone (feedback 2026-12-08: Galaga after another demo's
    /// savestate showed garbage), the chips stay; power_on=false keeps the old reset.
    #[test]
    fn crt_load_switches_off_and_on() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../roms");
        let Ok(roms) = roms::load(&dir) else {
            eprintln!("no ROMs – skipped");
            return;
        };
        let crt = badline_core::media::crt::Crt {
            version: 0x0100,
            hw_type: 0,
            hw_subtype: 0,
            exrom: false,
            game: true,
            name: "TEST".into(),
            chips: vec![badline_core::media::crt::Chip {
                kind: badline_core::media::crt::ChipKind::Rom,
                bank: 0,
                load: 0x8000,
                data: vec![0xEA; 0x2000],
            }],
        };
        let path = std::env::temp_dir().join(format!("badline-mcp-{}.crt", std::process::id()));
        std::fs::write(&path, crt.to_bytes()).unwrap();
        for (power_on, cleared) in [(None, true), (Some(false), false)] {
            let mut c = Box::new(C64::new(roms.clone()));
            c.set_sid_model(badline_core::c64::sid::SidModel::Mos8580);
            c.bus.ram[0x4000..0x4100].fill(0x5A);
            let mut st = State::with_c64(c, dir.clone());
            let mut args = json!({"path": path.to_string_lossy()});
            if let Some(p) = power_on {
                args["power_on"] = json!(p);
            }
            let out = st.tool("load_file", &args).unwrap();
            let m = st.m.c64().unwrap();
            assert_eq!(m.bus.ram[0x4000] != 0x5A, cleared, "{out}");
            assert!(m.bus.cart.is_some());
            assert_eq!(
                m.bus.sid.model(),
                badline_core::c64::sid::SidModel::Mos8580,
                "chips kept"
            );
        }
        let _ = std::fs::remove_file(&path);
    }
}
