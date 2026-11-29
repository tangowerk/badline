//! Minimal MCP server (streamable HTTP transport, JSON responses only, no SSE).
//!
//! Endpoint: `POST /mcp` with JSON-RPC 2.0. Binds to localhost by default and rejects
//! foreign `Origin` headers (DNS-rebinding protection). One machine per server process.

use std::path::PathBuf;

use badline_core::c64::C64;
use badline_core::cpu::disasm;
use badline_core::machine::{BareMachine, Machine};
use serde_json::{Value, json};
use tiny_http::{Header, Method, Response, Server};

use crate::{roms, util};

const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_RUN_CYCLES: u64 = 2_000_000_000;
const MAX_STEP: u64 = 100_000;
const MAX_TRACE_LINES: usize = 200;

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
    let mut state = State {
        m,
        roms_dir,
        session: format!("badline-{}", std::process::id()),
    };

    for mut req in server.incoming_requests() {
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
        } else if path != "/mcp" {
            Response::from_string("not found").with_status_code(404)
        } else {
            match req.method() {
                Method::Post => {
                    let mut body = String::new();
                    if req.as_reader().read_to_string(&mut body).is_err() {
                        Response::from_string("bad body").with_status_code(400)
                    } else {
                        state.handle_http(&body)
                    }
                }
                Method::Delete => Response::from_string("").with_status_code(200),
                _ => Response::from_string("method not allowed").with_status_code(405),
            }
        };
        let _ = req.respond(resp);
    }
    Ok(())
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

struct State {
    m: Mach,
    roms_dir: PathBuf,
    session: String,
}

fn header(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap()
}

impl State {
    fn handle_http(&mut self, body: &str) -> Response<std::io::Cursor<Vec<u8>>> {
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
                    "instructions": "badline M2: C64 (6510 + PLA memory map, stock ROMs; VIC/CIA/SID are stubs, \
                no video yet) or a bare 6510 on flat RAM (machine_reset machine=bare). Addresses accept $C000, 0xC000 or decimal. \
                C64 flow: machine_reset(boot=true) -> load_file(prg, run=true) or type_text -> run -> screen_text. \
                Bare flow: write_memory/load_file -> set_registers(pc) -> step/run -> get_registers/read_memory."
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tool_list()})),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let r = self.call_tool(name, &args);
                Ok(match r {
                    Ok(text) => json!({"content":[{"type":"text","text":text}]}),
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

    fn call_tool(&mut self, name: &str, a: &Value) -> Result<String, String> {
        let flag = |k: &str| a.get(k).and_then(Value::as_bool).unwrap_or(false);
        // Machine-specific tools first.
        match name {
            "machine_reset" => {
                let kind = a
                    .get("machine")
                    .and_then(Value::as_str)
                    .unwrap_or(self.m.name());
                let bps = self.m.dynm().breakpoints().to_vec();
                let mut out = String::new();
                match kind {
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
                            self.m = Mach::C64(new_c64(&self.roms_dir)?);
                            out.push_str("C64 powered on\n");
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
                if !m.type_text(&text, max.min(MAX_RUN_CYCLES)) {
                    return Err("keyboard buffer not consumed in time (is the program reading keys via the KERNAL?)".into());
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
                let path = str_arg(a, "path")?;
                let addr = opt_addr(a, "address")?;
                let is_prg = path.to_ascii_lowercase().ends_with(".prg");
                let mut out = String::new();
                if let (Mach::C64(m), true, None) = (&mut self.m, is_prg, addr) {
                    let data = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
                    let (start, end) = m.load_prg(&data)?;
                    out.push_str(&format!(
                        "loaded ${start:04X}-${:04X} (BASIC pointers set)\n",
                        end.wrapping_sub(1)
                    ));
                    if flag("run") {
                        if !m.type_text("RUN\n", 20_000_000) {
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
            "read_memory" => {
                let addr = addr_arg(a, "address")?;
                let len = a
                    .get("length")
                    .map(num)
                    .transpose()?
                    .unwrap_or(16)
                    .clamp(1, 4096) as usize;
                let raw = a.get("view").and_then(Value::as_str) == Some("ram");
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

fn json_response(v: &Value, status: u16) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(v.to_string())
        .with_status_code(status)
        .with_header(header("Content-Type", "application/json"))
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

fn tool_list() -> Value {
    let addr =
        json!({"type": ["string", "integer"], "description": "Address: $C000, 0xC000 or decimal"});
    json!([
        {"name":"machine_reset","description":"Reset or switch the machine (breakpoints are kept). machine: 'c64' (default if ROMs present) or 'bare'. C64: reset button (RAM kept), power_on=true for a cold start, boot=true runs to READY. and returns the screen. Bare: CPU registers cleared, PC=$0000; clear_memory; hardware_reset runs the 7-cycle reset sequence via $FFFC.",
         "inputSchema":{"type":"object","properties":{"machine":{"type":"string","enum":["c64","bare"]},"power_on":{"type":"boolean"},"boot":{"type":"boolean"},"clear_memory":{"type":"boolean"},"hardware_reset":{"type":"boolean"}}}},
        {"name":"load_file","description":"Load a binary or .prg from the local filesystem. On the C64 a .prg without address is loaded like LOAD\"…\",8,1 into RAM with BASIC pointers set; run=true then types RUN (BASIC must be at READY.). Optionally set PC.",
         "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"address":addr,"pc":addr,"run":{"type":"boolean"}},"required":["path"]}},
        {"name":"screen_text","description":"C64: the 40x25 text screen as ASCII (screen codes decoded, reverse video ignored).",
         "inputSchema":{"type":"object","properties":{}}},
        {"name":"type_text","description":"C64: type text via the KERNAL keyboard buffer ('\\n' or a newline = RETURN), run until consumed plus settle_cycles (default 200000), return the screen.",
         "inputSchema":{"type":"object","properties":{"text":{"type":"string"},"max_cycles":{"type":["string","integer"]},"settle_cycles":{"type":["string","integer"]}},"required":["text"]}},
        {"name":"write_memory","description":"Write bytes (hex string, e.g. 'A9 01 8D 00 04') through the CPU view (C64: RAM under ROMs, I/O registers when banked in).",
         "inputSchema":{"type":"object","properties":{"address":addr,"hex":{"type":"string"}},"required":["address","hex"]}},
        {"name":"read_memory","description":"Hex dump of memory (VICE monitor style), up to 4096 bytes. view: 'cpu' (default, current banking incl. ROM/I/O) or 'ram' (C64: underlying RAM).",
         "inputSchema":{"type":"object","properties":{"address":addr,"length":{"type":["string","integer"]},"view":{"type":"string","enum":["cpu","ram"]}},"required":["address"]}},
        {"name":"get_registers","description":"CPU registers, flags and cycle counter.",
         "inputSchema":{"type":"object","properties":{}}},
        {"name":"set_registers","description":"Set CPU registers (a,x,y,s,p,pc) and input lines (irq,nmi,rdy booleans; irq/nmi true = asserted). Setting pc puts the CPU at an instruction boundary.",
         "inputSchema":{"type":"object","properties":{"a":addr,"x":addr,"y":addr,"s":addr,"p":addr,"pc":addr,"irq":{"type":"boolean"},"nmi":{"type":"boolean"},"rdy":{"type":"boolean"}}}},
        {"name":"step","description":"Execute `count` instructions (or single cycles with cycles=true) and return a trace (max 200 lines).",
         "inputSchema":{"type":"object","properties":{"count":{"type":["string","integer"]},"cycles":{"type":"boolean"}}}},
        {"name":"run","description":"Run until breakpoint, trap (jump/branch to self), JAM, or max_cycles (default 10M).",
         "inputSchema":{"type":"object","properties":{"max_cycles":{"type":["string","integer"]}}}},
        {"name":"breakpoints","description":"Add/remove/clear PC breakpoints; returns the list.",
         "inputSchema":{"type":"object","properties":{"add":{"type":"array","items":addr},"remove":{"type":"array","items":addr},"clear":{"type":"boolean"}}}},
        {"name":"disassemble","description":"Disassemble `count` instructions from address (default PC).",
         "inputSchema":{"type":"object","properties":{"address":addr,"count":{"type":["string","integer"]}}}}
    ])
}
