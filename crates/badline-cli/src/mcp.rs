//! Minimal MCP server (streamable HTTP transport, JSON responses only, no SSE).
//!
//! Endpoint: `POST /mcp` with JSON-RPC 2.0. Binds to localhost by default and rejects
//! foreign `Origin` headers (DNS-rebinding protection). One machine per server process.

use badline_core::cpu::disasm;
use badline_core::machine::BareMachine;
use serde_json::{Value, json};
use tiny_http::{Header, Method, Response, Server};

use crate::util;

const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_RUN_CYCLES: u64 = 2_000_000_000;
const MAX_STEP: u64 = 100_000;
const MAX_TRACE_LINES: usize = 200;

pub fn serve(listen: &str) -> Result<(), String> {
    let server = Server::http(listen).map_err(|e| format!("bind {listen}: {e}"))?;
    eprintln!("badline MCP server on http://{listen}/mcp");
    let mut state = State {
        m: BareMachine::new(),
        session: format!("badline-{}", std::process::id()),
    };
    state.m.cpu.set_pc(0);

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

struct State {
    m: BareMachine,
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
                    "instructions": "badline M1: bare 6510 test machine (flat 64 KiB RAM, no C64 memory map yet). \
                Addresses accept $C000, 0xC000 or decimal. Typical flow: write_memory/load_file -> set_registers(pc) -> step/run -> get_registers/read_memory."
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
        let m = &mut self.m;
        match name {
            "machine_reset" => {
                if a.get("clear_memory")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    m.bus.mem.fill(0);
                }
                if a.get("hardware_reset")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    m.cpu = badline_core::cpu::Cpu::new();
                    for _ in 0..7 {
                        m.tick();
                    }
                } else {
                    let bps = std::mem::take(&mut m.breakpoints);
                    m.cpu = badline_core::cpu::Cpu::new();
                    m.cpu.set_pc(0);
                    m.breakpoints = bps;
                }
                Ok(util::regs_line(&m.cpu))
            }
            "load_file" => {
                let path = str_arg(a, "path")?;
                let addr = opt_addr(a, "address")?;
                let (load, len) = util::load_file(m, &path, addr)?;
                if let Some(pc) = opt_addr(a, "pc")? {
                    m.cpu.set_pc(pc);
                }
                Ok(format!(
                    "loaded {len} bytes at ${load:04X}\n{}",
                    util::regs_line(&m.cpu)
                ))
            }
            "write_memory" => {
                let addr = addr_arg(a, "address")?;
                let bytes = util::parse_hex_bytes(&str_arg(a, "hex")?)?;
                m.load(addr, &bytes);
                Ok(format!("wrote {} bytes at ${addr:04X}", bytes.len()))
            }
            "read_memory" => {
                let addr = addr_arg(a, "address")?;
                let len = a
                    .get("length")
                    .map(num)
                    .transpose()?
                    .unwrap_or(16)
                    .clamp(1, 4096) as usize;
                Ok(util::hex_dump(m, addr, len))
            }
            "get_registers" => Ok(util::regs_line(&m.cpu)),
            "set_registers" => {
                for (k, dst) in [
                    ("a", &mut m.cpu.a),
                    ("x", &mut m.cpu.x),
                    ("y", &mut m.cpu.y),
                    ("s", &mut m.cpu.s),
                    ("p", &mut m.cpu.p),
                ] {
                    if let Some(v) = a.get(k) {
                        *dst = u8::try_from(num(v)?).map_err(|_| format!("{k} out of range"))?;
                    }
                }
                if let Some(pc) = opt_addr(a, "pc")? {
                    m.cpu.set_pc(pc);
                }
                for (k, dst) in [
                    ("irq", &mut m.cpu.irq),
                    ("nmi", &mut m.cpu.nmi),
                    ("rdy", &mut m.cpu.rdy),
                ] {
                    if let Some(v) = a.get(k).and_then(Value::as_bool) {
                        *dst = v;
                    }
                }
                Ok(util::regs_line(&m.cpu))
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
                    let pc = m.cpu.pc;
                    if (i as usize) < MAX_TRACE_LINES && (cycles || m.cpu.at_instruction_boundary())
                    {
                        let (text, _) = util::disasm_at(m, pc);
                        out.push_str(&format!(
                            "{pc:04X}  {text:<24} {}\n",
                            util::regs_line(&m.cpu)
                        ));
                    }
                    if cycles {
                        m.tick();
                    } else {
                        m.step();
                    }
                    if m.cpu.is_jammed() {
                        out.push_str("CPU jammed\n");
                        break;
                    }
                }
                out.push_str(&format!("=> {}", util::regs_line(&m.cpu)));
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
                Ok(format!("stop: {stop}\n{}", util::regs_line(&m.cpu)))
            }
            "breakpoints" => {
                if a.get("clear").and_then(Value::as_bool).unwrap_or(false) {
                    m.breakpoints.clear();
                }
                for v in a.get("add").and_then(Value::as_array).into_iter().flatten() {
                    let addr = addr_value(v)?;
                    if !m.breakpoints.contains(&addr) {
                        m.breakpoints.push(addr);
                    }
                }
                for v in a
                    .get("remove")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let addr = addr_value(v)?;
                    m.breakpoints.retain(|b| *b != addr);
                }
                let list: Vec<String> = m.breakpoints.iter().map(|b| format!("${b:04X}")).collect();
                Ok(format!("breakpoints: [{}]", list.join(", ")))
            }
            "disassemble" => {
                let mut pc = opt_addr(a, "address")?.unwrap_or(m.cpu.pc);
                let count = a
                    .get("count")
                    .map(num)
                    .transpose()?
                    .unwrap_or(10)
                    .clamp(1, 500);
                let mut out = String::new();
                for _ in 0..count {
                    let (text, len) = disasm::disassemble(pc, |x| m.bus.mem[x as usize]);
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
        {"name":"machine_reset","description":"Reset the CPU (registers cleared, PC=$0000). Options: clear_memory, hardware_reset (run the 7-cycle reset sequence via $FFFC). Breakpoints are kept.",
         "inputSchema":{"type":"object","properties":{"clear_memory":{"type":"boolean"},"hardware_reset":{"type":"boolean"}}}},
        {"name":"load_file","description":"Load a binary or .prg (uses its load address) from the local filesystem. Optionally set PC.",
         "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"address":addr,"pc":addr},"required":["path"]}},
        {"name":"write_memory","description":"Write bytes (hex string, e.g. 'A9 01 8D 00 04') to memory.",
         "inputSchema":{"type":"object","properties":{"address":addr,"hex":{"type":"string"}},"required":["address","hex"]}},
        {"name":"read_memory","description":"Hex dump of memory (VICE monitor style), up to 4096 bytes.",
         "inputSchema":{"type":"object","properties":{"address":addr,"length":{"type":["string","integer"]}},"required":["address"]}},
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
