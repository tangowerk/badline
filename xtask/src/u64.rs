//! `cargo xtask u64-oracle`: run a probe PRG on the Ultimate 64 (REST API) and on
//! badline, wait for its done flag, and diff RAM ranges; optionally record the U64's
//! UDP audio stream. The U64 is a black-box oracle only (SPEC "Decisions (M6 SID)"):
//! its firmware/FPGA sources are never read, and data measured from its UltiSID stays
//! local (`target/u64/`).
//!
//! Host from `BADLINE_U64_HOST`, optional `BADLINE_U64_PASSWORD` (X-Password header).
//! Configuration changes are volatile: every run writes the previous values back at
//! the end; `save_to_flash` and `poweroff` are never used.

use std::io::Read;
use std::net::UdpSocket;

use badline_core::c64::sid::SidModel;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use badline_cli::testprogs as tp;
use badline_core::c64::C64;
use badline_core::machine::Machine;

/// PAL audio stream rate (Fc × 16/9 × 15 / 77 / 32, from the U64 data-stream docs).
pub const AUDIO_RATE: u32 = 47_983;
const AUDIO_PORT: u16 = 11001;
const AUDIO_GROUP: std::net::Ipv4Addr = std::net::Ipv4Addr::new(239, 0, 1, 65);

/// Retry a request on transport errors (the U64's web server sometimes drops
/// connections, e.g. right after power-on). HTTP status errors are returned at once.
fn retry<T>(mut f: impl FnMut() -> Result<T, ureq::Error>) -> Result<T, ureq::Error> {
    let mut wait = Duration::from_millis(500);
    for _ in 0..5 {
        match f() {
            Err(e) if !matches!(e, ureq::Error::StatusCode(_)) => {
                eprintln!("U64: {e}, retrying");
                std::thread::sleep(wait);
                wait *= 2;
            }
            r => return r,
        }
    }
    f()
}

pub struct Client {
    base: String,
    password: Option<String>,
}

impl Client {
    pub fn from_env() -> Result<Client, String> {
        let host = std::env::var("BADLINE_U64_HOST")
            .map_err(|_| "set BADLINE_U64_HOST to the Ultimate 64's address".to_string())?;
        Ok(Client {
            base: format!("http://{host}/v1"),
            password: std::env::var("BADLINE_U64_PASSWORD").ok(),
        })
    }

    pub fn host(&self) -> &str {
        self.base
            .trim_start_matches("http://")
            .trim_end_matches("/v1")
    }

    fn auth<B>(&self, r: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        match &self.password {
            Some(p) => r.header("X-Password", p),
            None => r,
        }
    }

    fn put(&self, path: &str) -> Result<(), String> {
        retry(|| {
            self.auth(ureq::put(format!("{}/{path}", self.base)))
                .send_empty()
                .map(|_| ())
        })
        .map_err(|e| format!("U64 PUT {path}: {e}"))
    }

    /// Reset, load and RUN a PRG (sent as the request body).
    pub fn run_prg(&self, prg: &[u8]) -> Result<(), String> {
        retry(|| {
            self.auth(ureq::post(format!("{}/runners:run_prg", self.base)))
                .header("Content-Type", "application/octet-stream")
                .send(prg)
                .map(|_| ())
        })
        .map_err(|e| format!("U64 run_prg: {e}"))
    }

    /// DMA write of up to 128 bytes.
    pub fn write_mem(&self, addr: u16, data: &[u8]) -> Result<(), String> {
        let hex: String = data.iter().map(|b| format!("{b:02X}")).collect();
        self.put(&format!("machine:writemem?address={addr:04X}&data={hex}"))
    }

    /// Play a SID file (body) with the built-in player; `song` is 1-based.
    pub fn sid_play(&self, sid: &[u8], song: u16) -> Result<(), String> {
        self.auth(ureq::post(format!(
            "{}/runners:sidplay?songnr={song}",
            self.base
        )))
        .header("Content-Type", "application/octet-stream")
        .send(sid)
        .map_err(|e| format!("U64 sidplay: {e}"))?;
        Ok(())
    }

    pub fn reset(&self) -> Result<(), String> {
        self.put("machine:reset")
    }

    pub fn read_mem(&self, addr: u16, len: usize) -> Result<Vec<u8>, String> {
        if len == 0 || addr as usize + len > 0x10000 {
            return Err(format!("bad range ${addr:04X}+{len}"));
        }
        let mut tries = 0;
        let out = loop {
            let r = retry(|| {
                self.auth(ureq::get(format!(
                    "{}/machine:readmem?address={addr:04X}&length={len}",
                    self.base
                )))
                .call()
            })
            .map_err(|e| format!("U64 readmem: {e}"))
            .and_then(|mut resp| {
                let mut out = Vec::with_capacity(len);
                resp.body_mut()
                    .as_reader()
                    .read_to_end(&mut out)
                    .map_err(|e| format!("U64 readmem body: {e}"))?;
                Ok(out)
            });
            match r {
                Err(e) if tries < 4 => {
                    tries += 1;
                    eprintln!("{e}, retrying");
                    std::thread::sleep(Duration::from_secs(1));
                }
                r => break r?,
            }
        };
        if out.len() != len {
            return Err(format!("U64 readmem: got {} of {len} bytes", out.len()));
        }
        Ok(out)
    }

    /// Volatile config change: `category`, `item`, `value` (e.g. "UltiSID Configuration",
    /// "UltiSID 1 Filter Curve", "6581").
    pub fn set_config(&self, category: &str, item: &str, value: &str) -> Result<(), String> {
        let enc = |s: &str| s.replace(' ', "%20");
        self.put(&format!(
            "configs/{}/{}?value={}",
            enc(category),
            enc(item),
            enc(value)
        ))
    }

    /// Current value of a config item (`"current"` field of the item JSON).
    pub fn get_config(&self, category: &str, item: &str) -> Result<String, String> {
        let enc = |s: &str| s.replace(' ', "%20");
        let mut resp = self
            .auth(ureq::get(format!(
                "{}/configs/{}/{}",
                self.base,
                enc(category),
                enc(item)
            )))
            .call()
            .map_err(|e| format!("U64 config {item}: {e}"))?;
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| e.to_string())?;
        let rest = body
            .split_once("\"current\"")
            .and_then(|(_, r)| r.split_once('"'))
            .map(|(_, r)| r)
            .ok_or_else(|| format!("U64 config {item}: no current value"))?;
        Ok(rest.split('"').next().unwrap_or_default().to_string())
    }

    /// Record `seconds` of the stereo audio stream (left/right i16 interleaved).
    /// Lost packets are filled with silence and counted.
    pub fn record_audio(&self, seconds: f64) -> Result<(Vec<i16>, u32), String> {
        // Firmware 3.15a rejects unicast IPs ("Network Host Resolve Error"); multicast works.
        let probe = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
        probe
            .connect((self.host(), 80))
            .map_err(|e| e.to_string())?;
        let std::net::IpAddr::V4(me) = probe.local_addr().map_err(|e| e.to_string())?.ip() else {
            return Err("U64 audio: no IPv4 route".into());
        };
        let sock = UdpSocket::bind(("0.0.0.0", AUDIO_PORT)).map_err(|e| e.to_string())?;
        sock.join_multicast_v4(&AUDIO_GROUP, &me)
            .map_err(|e| e.to_string())?;
        sock.set_read_timeout(Some(Duration::from_millis(500)))
            .map_err(|e| e.to_string())?;
        self.put(&format!(
            "streams/audio:start?ip={AUDIO_GROUP}:{AUDIO_PORT}"
        ))?;
        let want = (seconds * AUDIO_RATE as f64) as usize * 2;
        let mut samples = Vec::with_capacity(want);
        let mut last: Option<u16> = None;
        let mut lost = 0u32;
        let mut buf = [0u8; 1024];
        let deadline = Instant::now() + Duration::from_secs_f64(seconds + 5.0);
        let result = loop {
            if samples.len() >= want {
                break Ok(());
            }
            if Instant::now() > deadline {
                break Err("U64 audio: stream stalled".to_string());
            }
            let n = match sock.recv(&mut buf) {
                Ok(n) => n,
                Err(_) => continue,
            };
            if n != 770 {
                continue;
            }
            let seq = u16::from_le_bytes([buf[0], buf[1]]);
            if let Some(l) = last {
                let gap = seq.wrapping_sub(l).wrapping_sub(1);
                if gap > 0 && gap < 1000 {
                    lost += gap as u32;
                    samples.resize(samples.len() + gap as usize * 384, 0);
                }
            }
            last = Some(seq);
            samples.extend(
                buf[2..770]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| i16::from_le_bytes(*c)),
            );
        };
        let _ = self.put("streams/audio:stop");
        result?;
        samples.truncate(want);
        Ok((samples, lost))
    }
}

const CATEGORY: &str = "UltiSID Configuration";

/// UltiSID settings that stand in for a 6581 until real chips arrive (SPEC M6).
const PROFILES: &[(&str, &[(&str, &str)])] = &[
    (
        "6581",
        &[
            ("UltiSID 1 Filter Curve", "6581"),
            ("UltiSID 1 Filter Resonance", "Low"),
            ("UltiSID 1 Combined Waveforms", "6581"),
        ],
    ),
    (
        "6581alt",
        &[
            ("UltiSID 1 Filter Curve", "6581 Alt"),
            ("UltiSID 1 Filter Resonance", "Low"),
            ("UltiSID 1 Combined Waveforms", "6581"),
        ],
    ),
    (
        "6581hi",
        &[
            ("UltiSID 1 Filter Curve", "6581"),
            ("UltiSID 1 Filter Resonance", "High"),
            ("UltiSID 1 Combined Waveforms", "6581"),
        ],
    ),
    (
        "8580",
        &[
            ("UltiSID 1 Filter Curve", "8580 Lo"),
            ("UltiSID 1 Filter Resonance", "Low"),
            ("UltiSID 1 Combined Waveforms", "8580"),
        ],
    ),
];

pub struct Options {
    pub prg: PathBuf,
    /// RAM address and value the probe writes when it is done.
    pub done: (u16, u8),
    pub dumps: Vec<(u16, usize)>,
    pub profile: Option<String>,
    /// Seconds of audio to record after the start (0 = none).
    pub audio: f64,
    pub timeout: f64,
    pub no_badline: bool,
    pub out: PathBuf,
}

pub fn usage() -> &'static str {
    "usage: cargo xtask u64-oracle <prg> [--done ADDR=VAL] [--dump ADDR:LEN]… \
     [--profile 6581|6581alt|6581hi|8580] [--audio SECS] [--timeout SECS] [--no-badline] [--out DIR]"
}

fn parse_hex(s: &str) -> Result<u32, String> {
    let t = s.trim_start_matches('$').trim_start_matches("0x");
    u32::from_str_radix(t, 16).map_err(|e| format!("bad hex {s}: {e}"))
}

pub fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        prg: PathBuf::new(),
        done: (0x02, 0xA5),
        dumps: Vec::new(),
        profile: Some("6581".into()),
        audio: 0.0,
        timeout: 30.0,
        no_badline: false,
        out: crate::root().join("target/u64"),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--done" => {
                let v = val()?;
                let (addr, value) = v.split_once('=').ok_or("--done ADDR=VAL")?;
                o.done = (parse_hex(addr)? as u16, parse_hex(value)? as u8);
            }
            "--dump" => {
                let v = val()?;
                let (addr, len) = v.split_once(':').ok_or("--dump ADDR:LEN")?;
                let len = len.parse().map_err(|e| format!("bad length {len}: {e}"))?;
                o.dumps.push((parse_hex(addr)? as u16, len));
            }
            "--profile" => {
                let p = val()?;
                o.profile = if p == "none" { None } else { Some(p) };
            }
            "--audio" => o.audio = val()?.parse().map_err(|e| format!("{e}"))?,
            "--timeout" => o.timeout = val()?.parse().map_err(|e| format!("{e}"))?,
            "--no-badline" => o.no_badline = true,
            "--out" => o.out = PathBuf::from(val()?),
            p if !p.starts_with("--") && o.prg.as_os_str().is_empty() => o.prg = PathBuf::from(p),
            _ => return Err(usage().into()),
        }
    }
    if o.prg.as_os_str().is_empty() {
        return Err(usage().into());
    }
    if o.dumps.is_empty() {
        o.dumps.push((0xC000, 0x1000));
    }
    Ok(o)
}

/// Run `f` with the UltiSID `profile` applied; the changed items are snapshotted and
/// written back afterwards (load_from_flash does not revert runtime changes on
/// firmware 3.15a).
/// Run `f` with config `items` of `category` set, then write the old values back.
pub(crate) fn with_config<T>(
    u: &Client,
    category: &str,
    items: &[(&str, &str)],
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let mut saved = Vec::new();
    for (item, value) in items {
        saved.push((*item, u.get_config(category, item)?));
        u.set_config(category, item, value)?;
    }
    let result = f();
    let restore: Result<(), String> = saved
        .iter()
        .try_for_each(|(item, value)| u.set_config(category, item, value));
    let r = result?;
    restore?;
    Ok(r)
}

fn with_profile<T>(
    u: &Client,
    profile: Option<&str>,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let mut saved: Vec<(&str, String)> = Vec::new();
    if let Some(p) = profile {
        let (_, items) = PROFILES
            .iter()
            .find(|(n, _)| *n == p)
            .ok_or_else(|| format!("unknown profile {p}"))?;
        for (item, value) in *items {
            saved.push((item, u.get_config(CATEGORY, item)?));
            u.set_config(CATEGORY, item, value)?;
        }
    }
    let result = f();
    let restore: Result<(), String> = saved
        .iter()
        .try_for_each(|(item, value)| u.set_config(CATEGORY, item, value));
    let r = result?;
    restore?;
    Ok(r)
}

fn u64_side(o: &Options, prg: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let u = Client::from_env()?;
    let (dumps, audio) = with_profile(&u, o.profile.as_deref(), || {
        // RAM survives the reset inside run_prg: clear a stale done flag first.
        u.write_mem(o.done.0, &[!o.done.1])?;
        u.run_prg(prg)?;
        let audio = if o.audio > 0.0 {
            Some(u.record_audio(o.audio)?)
        } else {
            None
        };
        let deadline = Instant::now() + Duration::from_secs_f64(o.timeout);
        loop {
            if u.read_mem(o.done.0, 1)?[0] == o.done.1 {
                break;
            }
            if Instant::now() > deadline {
                return Err(format!(
                    "U64: done flag ${:04X}=${:02X} not seen",
                    o.done.0, o.done.1
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let dumps = o
            .dumps
            .iter()
            .map(|&(a, l)| u.read_mem(a, l))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((dumps, audio))
    })?;
    if let Some((samples, lost)) = audio {
        let stem = o.prg.file_name().unwrap_or_default().to_string_lossy();
        let path = o.out.join(format!("{stem}.u64.wav"));
        std::fs::write(&path, badline_cli::audio::wav_i16(&samples, 2, AUDIO_RATE))
            .map_err(|e| e.to_string())?;
        println!(
            "U64 audio: {:.1} s, {lost} packets lost → {}",
            o.audio,
            path.display()
        );
    }
    Ok(dumps)
}

fn badline_side(o: &Options, prg: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let roms = badline_cli::roms::load(&crate::root().join("roms"))?;
    let mut m: C64 = tp::boot(roms, None)?.plain;
    m.load_prg(prg)?;
    m.type_text_buffered("RUN\n", 1_000_000);
    let limit = m.cpu.cycles + (o.timeout * 985_248.0) as u64;
    while m.bus.peek(o.done.0) != o.done.1 {
        if m.cpu.cycles >= limit {
            return Err(format!(
                "badline: done flag ${:04X}=${:02X} not seen",
                o.done.0, o.done.1
            ));
        }
        m.step();
    }
    Ok(o.dumps
        .iter()
        .map(|&(a, l)| {
            (0..l)
                .map(|i| m.bus.peek(a.wrapping_add(i as u16)))
                .collect()
        })
        .collect())
}

pub fn run(o: &Options) -> Result<(), String> {
    let prg = std::fs::read(&o.prg).map_err(|e| format!("{}: {e}", o.prg.display()))?;
    std::fs::create_dir_all(&o.out).map_err(|e| e.to_string())?;
    let stem = o.prg.file_name().unwrap_or_default().to_string_lossy();
    let theirs = u64_side(o, &prg)?;
    let ours = if o.no_badline {
        None
    } else {
        Some(badline_side(o, &prg)?)
    };
    for (i, &(addr, len)) in o.dumps.iter().enumerate() {
        std::fs::write(o.out.join(format!("{stem}.{addr:04x}.u64.bin")), &theirs[i])
            .map_err(|e| e.to_string())?;
        let Some(ours) = &ours else {
            println!("${addr:04X}+{len}: saved");
            continue;
        };
        std::fs::write(
            o.out.join(format!("{stem}.{addr:04x}.badline.bin")),
            &ours[i],
        )
        .map_err(|e| e.to_string())?;
        let diffs: Vec<usize> = (0..len).filter(|&j| ours[i][j] != theirs[i][j]).collect();
        if diffs.is_empty() {
            println!("${addr:04X}+{len}: equal");
            continue;
        }
        println!(
            "${addr:04X}+{len}: {} bytes differ (badline/u64)",
            diffs.len()
        );
        for &j in diffs.iter().take(24) {
            println!(
                "  ${:04X}: {:02X}/{:02X}",
                addr as usize + j,
                ours[i][j],
                theirs[i][j]
            );
        }
    }
    println!("dumps in {}", o.out.display());
    Ok(())
}

/// Memory blocks (address, bytes) to write.
type Image = Vec<(u16, Vec<u8>)>;

/// Memory image of a tune started by badline's own PSID driver: the tune data plus the
/// driver (RAM that `start_sid_tune` changed outside the tune), and the driver address.
fn own_player_image(data: &[u8], song: u16) -> Result<(Image, u16), String> {
    let tune = badline_core::c64::psid::SidTune::parse(data)?;
    let roms = badline_cli::roms::load(&crate::root().join("roms"))?;
    let mut m = Box::new(C64::new(roms));
    if !m.run_until_ready(10_000_000) {
        return Err("badline: no READY.".into());
    }
    let before = m.bus.ram.clone();
    let driver = m.start_sid_tune(&tune, song)?;
    let (lo, hi) = (tune.load as usize, tune.load as usize + tune.data.len());
    let changed: Vec<usize> = (0..0x10000)
        .filter(|&i| (i < lo || i >= hi) && m.bus.ram[i] != before[i])
        .collect();
    let mut image = vec![(tune.load, tune.data.clone())];
    if let (Some(&a), Some(&b)) = (changed.first(), changed.last()) {
        image.push((a as u16, m.bus.ram[a..=b].to_vec()));
    }
    // The stub lives at $0801-$0814 and uses $02-$04.
    for (addr, bytes) in &image {
        let (a, b) = (*addr as usize, *addr as usize + bytes.len());
        if a < 0x0815 && b > 0x0801 || a < 0x05 {
            return Err(format!("image ${a:04X}-${b:04X} overlaps the start stub"));
        }
    }
    Ok((image, driver))
}

/// Play a tune on the U64 through badline's PSID driver instead of the built-in player:
/// a stub (BASIC SYS) waits for $02 = $A5, the image is written by DMA, then the stub
/// jumps to the driver via ($0003). Recording starts before the flag is set (the stream
/// restarts late after run_prg); the A/B tools align by cross-correlation.
fn own_player_record(
    u: &Client,
    data: &[u8],
    song: u16,
    seconds: f64,
) -> Result<(Vec<i16>, u32), String> {
    let (image, driver) = own_player_image(data, song)?;
    let stub: [u8; 22] = [
        0x01, 0x08, // load address
        0x0b, 0x08, 0x0a, 0x00, 0x9e, 0x32, 0x30, 0x36, 0x31, 0x00, 0x00, 0x00, // SYS 2061
        0xa5, 0x02, 0xc9, 0xa5, 0xd0, 0xfa, // wait: LDA $02, CMP #$A5, BNE wait
        0x6c, 0x03, // JMP ($0003)
    ];
    let mut prg = stub.to_vec();
    prg.push(0x00);
    u.write_mem(0x02, &[0])?;
    u.run_prg(&prg)?;
    std::thread::sleep(Duration::from_secs(3));
    for (addr, bytes) in &image {
        for (i, chunk) in bytes.chunks(128).enumerate() {
            u.write_mem(addr + (i * 128) as u16, chunk)?;
        }
    }
    u.write_mem(0x03, &driver.to_le_bytes())?;
    // The stream starts up to ~18 s after run_prg: wait, then record with the flag set
    // shortly after the recording began.
    std::thread::sleep(Duration::from_secs(18));
    std::thread::scope(|s| {
        let rec = s.spawn(|| u.record_audio(seconds + 2.0));
        std::thread::sleep(Duration::from_millis(1500));
        let flag = u.write_mem(0x02, &[0xA5]);
        let r = rec
            .join()
            .map_err(|_| "recording thread panicked".to_string())?;
        flag?;
        r
    })
}

pub fn sid_usage() -> &'static str {
    "usage: cargo xtask u64-sid <tune.sid> [--song N] [--seconds S] [--profile 6581|…] \
     [--chip 6581|8580] [--own-player] [--out DIR]"
}

/// `cargo xtask u64-sid`: record a tune on the U64 (built-in SID player, UltiSID
/// profile) and on badline at the stream rate, both as WAV for A/B listening.
pub fn sid(args: &[String]) -> Result<(), String> {
    let mut file = None;
    let mut song = 1u16;
    let mut seconds = 20.0;
    let mut profile = Some("6581".to_string());
    let mut out = crate::root().join("target/u64");
    let mut chip = SidModel::Mos6581;
    let mut own_player = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--song" => song = val()?.parse().map_err(|e| format!("{e}"))?,
            "--seconds" => seconds = val()?.parse().map_err(|e| format!("{e}"))?,
            "--profile" => {
                let p = val()?;
                profile = if p == "none" { None } else { Some(p) };
            }
            "--out" => out = PathBuf::from(val()?),
            "--chip" => chip = SidModel::parse(&val()?).ok_or("--chip 6581|8580")?,
            "--own-player" => own_player = true,
            f if !f.starts_with("--") && file.is_none() => file = Some(PathBuf::from(f)),
            _ => return Err(sid_usage().into()),
        }
    }
    let file = file.ok_or_else(|| sid_usage().to_string())?;
    let data = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let stem = file
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();

    let u = Client::from_env()?;
    // The built-in player plays at $D400: for the 8580 (socket 2) swap the socket
    // addresses for this run (RAM config only, restored afterwards).
    let swap: &[(&str, &str)] = if chip == SidModel::Mos8580 {
        &[
            ("SID Socket 1 Address", "$D420"),
            ("SID Socket 2 Address", "$D400"),
        ]
    } else {
        &[]
    };
    let (samples, lost) = with_config(&u, "SID Addressing", swap, || {
        with_profile(&u, profile.as_deref(), || {
            let r = if own_player {
                own_player_record(&u, &data, song, seconds)
            } else {
                u.sid_play(&data, song)?;
                u.record_audio(seconds)
            };
            // Stop the music again.
            let _ = u.reset();
            r
        })
    })?;
    let path = out.join(format!("{stem}-{song}.u64.wav"));
    std::fs::write(&path, badline_cli::audio::wav_i16(&samples, 2, AUDIO_RATE))
        .map_err(|e| e.to_string())?;
    println!("U64: {} ({lost} packets lost)", path.display());

    let tune = badline_core::c64::psid::SidTune::parse(&data)?;
    let roms = badline_cli::roms::load(&crate::root().join("roms"))?;
    let mut m = Box::new(C64::new(roms));
    if !m.run_until_ready(10_000_000) {
        return Err("badline: no READY.".into());
    }
    m.set_sid_model(chip);
    m.start_sid_tune(&tune, song)?;
    // The U64 stream has its own analog path: compare against the chip output.
    m.set_sid_board(badline_core::c64::sid::Board::Off);
    m.set_audio_rate(AUDIO_RATE);
    let mut ours = Vec::new();
    let mut left = (seconds * 985_248.0) as u64;
    while left > 0 {
        let n = left.min(19_656);
        m.run_cycles(n);
        ours.extend(m.take_audio());
        left -= n;
    }
    let path = out.join(format!("{stem}-{song}.badline.wav"));
    std::fs::write(&path, badline_cli::audio::wav_f32(&ours, AUDIO_RATE))
        .map_err(|e| e.to_string())?;
    println!("badline: {}", path.display());
    Ok(())
}
