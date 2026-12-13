//! Greaseweazle (#70, M54): own driver for the USB flux reader/writer by Keir
//! Fraser. The command protocol follows the public-domain (Unlicense) host tools:
//! each command is `[cmd, len, args…]`, answered by `[cmd, ack]`; flux comes as a
//! byte stream (see [`decode_flux`]) terminated by 0.
//!
//! C64 disks are read on a 5.25" PC drive at side 0. On a 96 TPI (1.2 MB) drive
//! cylinder n is badline's half-track n (track 1 = cylinder 0); on a 48 TPI drive
//! cylinder n is whole track n + 1. All I/O stays here – the core only gets
//! finished [`FluxTrack`]s.

pub mod live;
pub mod port;
pub mod write;

use badline_core::media::{Disk, FluxTrack, HALF_TRACKS, d64, speed_zone};
use port::Port;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Command answers that take longer than this mean the unit hangs.
const TIMEOUT: Duration = Duration::from_secs(5);

mod cmd {
    pub const GET_INFO: u8 = 0;
    pub const SEEK: u8 = 2;
    pub const SET_PARAMS: u8 = 4;
    pub const GET_PARAMS: u8 = 5;
    pub const HEAD: u8 = 3;
    pub const MOTOR: u8 = 6;
    pub const READ_FLUX: u8 = 7;
    pub const WRITE_FLUX: u8 = 8;
    pub const GET_FLUX_STATUS: u8 = 9;
    pub const SELECT: u8 = 12;
    pub const DESELECT: u8 = 13;
    pub const SET_BUS_TYPE: u8 = 14;
    pub const ERASE_FLUX: u8 = 17;
    pub const RESET: u8 = 16;
    pub const GET_PIN: u8 = 20;
}

/// Flux stream opcodes after a 0xFF byte.
const OP_INDEX: u8 = 1;
const OP_SPACE: u8 = 2;
const OP_ASTABLE: u8 = 3;

fn ack_str(code: u8) -> &'static str {
    match code {
        1 => "bad command",
        2 => "no index pulse (no disk in the drive?)",
        3 => "track 0 not found",
        4 => "flux overflow (USB too slow)",
        5 => "flux underflow",
        6 => "disk is write protected",
        7 => "no drive unit selected",
        8 => "no bus type set",
        9 => "invalid unit number",
        10 => "invalid pin",
        11 => "invalid cylinder",
        12 => "out of SRAM",
        13 => "out of flash",
        _ => "unknown error",
    }
}

const ACK_FLUX_OVERFLOW: u8 = 4;
const ACK_FLUX_UNDERFLOW: u8 = 5;
pub const ACK_WRPROT: u8 = 6;

/// A failed command: the firmware's answer code (0 = transport problem).
#[derive(Debug)]
pub struct Error {
    pub ack: u8,
    pub msg: String,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl From<String> for Error {
    fn from(msg: String) -> Self {
        Error { ack: 0, msg }
    }
}

impl From<Error> for String {
    fn from(e: Error) -> Self {
        e.msg
    }
}

/// Firmware and hardware description (GetInfo 0).
#[derive(Clone, Debug)]
pub struct Info {
    pub major: u8,
    pub minor: u8,
    pub main_firmware: bool,
    pub max_cmd: u8,
    /// Tick rate of all flux times.
    pub sample_freq: u32,
    pub hw_model: u8,
    pub hw_submodel: u8,
    pub usb_speed: u8,
    pub mcu_id: u8,
    pub mcu_mhz: u16,
    pub mcu_sram_kb: u16,
    pub usb_buf_kb: u16,
}

impl Info {
    fn parse(r: &[u8; 32]) -> Info {
        let u16_at = |o: usize| u16::from_le_bytes([r[o], r[o + 1]]);
        let hw_model = if r[8] == 0 { 1 } else { r[8] };
        Info {
            major: r[0],
            minor: r[1],
            main_firmware: r[2] != 0,
            max_cmd: r[3],
            sample_freq: u32::from_le_bytes([r[4], r[5], r[6], r[7]]),
            hw_model,
            hw_submodel: r[9],
            usb_speed: r[10],
            mcu_id: r[11],
            mcu_mhz: u16_at(12),
            mcu_sram_kb: u16_at(14),
            usb_buf_kb: u16_at(16),
        }
    }

    /// "V4.1" etc. (names as the host tools print them).
    pub fn model(&self) -> String {
        let name = match (self.hw_model, self.hw_submodel) {
            (1, 0) => "F1",
            (1, 1) => "F1 Plus",
            (1, 2) => "F1 Plus (Unbuffered)",
            (4, 0) => "V4",
            (4, 1) => "V4 Slim",
            (4, 2) => "V4.1",
            (7, 0) => "F7 v1",
            (7, 1) => "F7 Plus (v1)",
            (7, 2) => "F7 Lightning",
            (7, 3) => "F7 v2",
            (7, 4) => "F7 Plus (v2)",
            (7, 5) => "F7 Lightning Plus",
            (7, 6) => "F7 Slim",
            (7, 7) => "F7 v3",
            (8, _) => return "Adafruit Floppy".into(),
            (m, s) => return format!("Greaseweazle (model {m}.{s})"),
        };
        format!("Greaseweazle {name}")
    }
}

/// Floppy bus and unit: PC (IBM) drives A/B, or Shugart units 0-2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriveSel {
    pub shugart: bool,
    pub unit: u8,
}

impl DriveSel {
    /// "A", "B" (PC cable, drive after/before the twist) or "0".."2" (Shugart).
    pub fn parse(s: &str) -> Result<DriveSel, String> {
        match s.to_ascii_uppercase().as_str() {
            "A" => Ok(DriveSel {
                shugart: false,
                unit: 0,
            }),
            "B" => Ok(DriveSel {
                shugart: false,
                unit: 1,
            }),
            "0" | "1" | "2" => Ok(DriveSel {
                shugart: true,
                unit: s.parse().unwrap(),
            }),
            _ => Err(format!("drive {s:?}: use A, B, 0, 1 or 2")),
        }
    }
}

/// An open Greaseweazle.
pub struct Unit {
    port: Port,
    pub path: PathBuf,
    pub info: Info,
    /// GET_INFO's answer as read at open (resync pattern after a stream abort).
    info_raw: [u8; 32],
}

impl Unit {
    /// Open `path`, or the first device that looks like a Greaseweazle.
    pub fn open(path: Option<&Path>) -> Result<Unit, String> {
        let path = match path {
            Some(p) => p.to_path_buf(),
            None => port::candidates()
                .into_iter()
                .next()
                .ok_or("no Greaseweazle found (plugged in? pass --device)")?,
        };
        let mut port = Port::open(&path)?;
        port.clear_comms()?;
        let mut unit = Unit {
            port,
            path,
            info: Info::parse(&[0; 32]),
            info_raw: [0; 32],
        };
        unit.cmd(&[cmd::GET_INFO, 3, 0])?;
        let mut r = [0u8; 32];
        unit.port.read_exact(&mut r, TIMEOUT)?;
        unit.info = Info::parse(&r);
        unit.info_raw = r;
        if !unit.info.main_firmware {
            return Err(format!(
                "{}: Greaseweazle is in firmware update mode",
                unit.path.display()
            ));
        }
        if (unit.info.major, unit.info.minor) < (0, 31) {
            return Err(format!(
                "{}: firmware {}.{} is too old (update it with `gw update`)",
                unit.path.display(),
                unit.info.major,
                unit.info.minor
            ));
        }
        Ok(unit)
    }

    fn cmd(&mut self, c: &[u8]) -> Result<(), Error> {
        self.port.write_all(c)?;
        let mut r = [0u8; 2];
        self.port.read_exact(&mut r, TIMEOUT)?;
        if r[0] != c[0] {
            return Err(format!(
                "Greaseweazle answered garbage ({:02x} to command {:02x})",
                r[0], c[0]
            )
            .into());
        }
        if r[1] != 0 {
            return Err(Error {
                ack: r[1],
                msg: format!("Greaseweazle: {}", ack_str(r[1])),
            });
        }
        Ok(())
    }

    /// The drive's sensors with its motor off: (/WRPROT pin 28, pin 34) levels, true
    /// = high. Selects the drive only for the reading (the LED stays dark).
    pub fn sense(&mut self, sel: DriveSel) -> Result<(bool, bool), Error> {
        self.cmd(&[cmd::SET_BUS_TYPE, 3, if sel.shugart { 2 } else { 1 }])?;
        self.cmd(&[cmd::SELECT, 3, sel.unit])?;
        let r = (|| {
            let mut v = [0u8];
            self.cmd(&[cmd::GET_PIN, 3, 28])?;
            self.port.read_exact(&mut v, TIMEOUT)?;
            let p28 = v[0] != 0;
            self.cmd(&[cmd::GET_PIN, 3, 34])?;
            self.port.read_exact(&mut v, TIMEOUT)?;
            Ok((p28, v[0] != 0))
        })();
        let _ = self.cmd(&[cmd::DESELECT, 2]);
        r
    }

    /// Select a drive, set its bus and start its motor; the returned guard stops
    /// the motor and deselects when dropped.
    /// Reset the unit: timing back to defaults, motors off, head position unknown
    /// (the next seek recalibrates at track 0).
    pub fn reset(&mut self) -> Result<(), Error> {
        self.cmd(&[cmd::RESET, 2])
    }

    /// The unit's drive timing (firmware RAM, back to defaults on a unit reset).
    pub fn delays(&mut self) -> Result<Delays, Error> {
        self.cmd(&[cmd::GET_PARAMS, 4, 0, 10])?;
        let mut r = [0u8; 10];
        self.port.read_exact(&mut r, TIMEOUT)?;
        let w = |i: usize| u16::from_le_bytes([r[2 * i], r[2 * i + 1]]);
        Ok(Delays {
            select_us: w(0),
            step_us: w(1),
            settle_ms: w(2),
            motor_ms: w(3),
            watchdog_ms: w(4),
        })
    }

    /// Set the drive timing (the first five fields; later firmware fields stay).
    pub fn set_delays(&mut self, d: &Delays) -> Result<(), Error> {
        let mut c = vec![cmd::SET_PARAMS, 13, 0];
        for v in [
            d.select_us,
            d.step_us,
            d.settle_ms,
            d.motor_ms,
            d.watchdog_ms,
        ] {
            c.extend_from_slice(&v.to_le_bytes());
        }
        self.cmd(&c)
    }

    /// Select drive `sel`, motor on. Call [`Unit::reset`] first when the head
    /// position may be off (a new session, a disk change): the first seek after it
    /// finds track 0 again – also a head that lost steps somewhere in the middle of
    /// the disk, where the track-0 sensor can't tell.
    pub fn drive(&mut self, sel: DriveSel) -> Result<Drive<'_>, Error> {
        self.setup(sel)?;
        Ok(Drive { unit: self, sel })
    }

    /// Bus type, step timing, select, motor on.
    fn setup(&mut self, sel: DriveSel) -> Result<(), Error> {
        self.cmd(&[cmd::SET_BUS_TYPE, 3, if sel.shugart { 2 } else { 1 }])?;
        let mut d = self.delays()?;
        if (d.step_us, d.settle_ms, d.motor_ms) != (STEP_US, SETTLE_MS, MOTOR_MS) {
            d.step_us = STEP_US;
            d.settle_ms = SETTLE_MS;
            d.motor_ms = MOTOR_MS;
            self.set_delays(&d)?;
        }
        self.cmd(&[cmd::SELECT, 3, sel.unit])?;
        self.cmd(&[cmd::MOTOR, 4, sel.unit, 1])
    }
}

/// Head step time: the usual 5.25" drive figure (the firmware default is 10 ms).
/// Measured on a JA-551 (100 random jumps of 1-34 tracks, sectors read right after
/// each): 4 ms still lands every time, 3 ms loses steps.
pub const STEP_US: u16 = 6000;
/// Spin-up wait after motor on (firmware default 750 ms). Measured on a JA-551
/// from standstill: cell timing reaches 300 rpm after ~130 ms, steady from ~170 ms
/// (M54 S6). A real-time disk's first access after the motor started must not wait
/// longer than the emulated 1541's DOS retries (it reported 21 READ ERROR with 750).
pub const MOTOR_MS: u16 = 200;

/// Settle time after the last step (firmware default 15 ms; reads start only after
/// it). The JA-551 reads cleanly even with 0.
pub const SETTLE_MS: u16 = 2;

/// Drive timing of the unit (GET/SET_PARAMS index 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delays {
    /// After asserting select, µs.
    pub select_us: u16,
    /// Per head step, µs.
    pub step_us: u16,
    /// After the last step, ms.
    pub settle_ms: u16,
    /// After motor on, ms.
    pub motor_ms: u16,
    /// Motor/select off after this long without commands, ms.
    pub watchdog_ms: u16,
}

/// A selected drive with its motor running.
pub struct Drive<'a> {
    unit: &'a mut Unit,
    sel: DriveSel,
}

impl Drop for Drive<'_> {
    fn drop(&mut self) {
        let _ = self.unit.cmd(&[cmd::MOTOR, 4, self.sel.unit, 0]);
        let _ = self.unit.cmd(&[cmd::DESELECT, 2]);
    }
}

impl Drive<'_> {
    pub fn info(&self) -> &Info {
        &self.unit.info
    }

    pub fn delays(&mut self) -> Result<Delays, Error> {
        self.unit.delays()
    }

    /// Find track 0 again (after a unit reset the next seek starts there).
    pub fn recalibrate(&mut self) -> Result<(), Error> {
        self.unit.reset()?;
        let sel = self.sel;
        self.unit.setup(sel)
    }

    pub fn set_delays(&mut self, d: &Delays) -> Result<(), Error> {
        self.unit.set_delays(d)
    }

    /// Move the heads to `cyl` and select side `head`.
    pub fn seek(&mut self, cyl: i16, head: u8) -> Result<(), Error> {
        match self.seek_once(cyl, head) {
            Err(e) if e.msg.contains("head position lost") => {
                self.recalibrate()?;
                self.seek_once(cyl, head)
            }
            r => r,
        }
    }

    fn seek_once(&mut self, cyl: i16, head: u8) -> Result<(), Error> {
        if let Ok(c) = i8::try_from(cyl) {
            self.unit.cmd(&[cmd::SEEK, 3, c as u8])?;
        } else {
            let b = cyl.to_le_bytes();
            self.unit.cmd(&[cmd::SEEK, 4, b[0], b[1]])?;
        }
        // The track-0 sensor must agree at cylinder 0 (and only there): a drive that
        // lost steps would otherwise deliver other tracks without any error.
        if cyl >= 0 {
            let trk0 = !self.pin(26)?;
            if (cyl == 0) != trk0 {
                return Err(format!(
                    "Greaseweazle: head position lost (track-0 sensor {} at cylinder {cyl}) – \
                     the drive missed steps",
                    if trk0 { "on" } else { "off" }
                )
                .into());
            }
        }
        self.unit.cmd(&[cmd::HEAD, 3, head])
    }

    /// Level of a floppy bus pin (26 = /TRK0, 28 = /WRPROT: false = asserted).
    pub fn pin(&mut self, pin: u8) -> Result<bool, Error> {
        self.unit.cmd(&[cmd::GET_PIN, 3, pin])?;
        let mut v = [0u8];
        self.unit.port.read_exact(&mut v, TIMEOUT)?;
        Ok(v[0] != 0)
    }

    /// Sample clock of the unit (ticks per second).
    pub fn freq(&self) -> u32 {
        self.unit.info.sample_freq
    }

    /// Write-protect tab present (the drive reports /WRPROT low).
    pub fn write_protected(&mut self) -> Result<bool, Error> {
        Ok(!self.pin(28)?)
    }

    /// Sample the current track for `revs` full revolutions (index to index); the
    /// stream starts anywhere, so it covers revs + 1 index pulses.
    pub fn read_flux(&mut self, revs: u16) -> Result<Flux, Error> {
        let mut tries = 0;
        loop {
            match self.read_flux_once(revs) {
                Err(e) if e.ack == ACK_FLUX_OVERFLOW && tries < 5 => tries += 1,
                r => return r,
            }
        }
    }

    /// Write flux intervals (sample ticks) from the index pulse to the next one.
    pub fn write_flux(&mut self, intervals: &[u64]) -> Result<(), Error> {
        let data = encode_flux(intervals, self.unit.info.sample_freq);
        let mut tries = 0;
        loop {
            match self.write_flux_once(&data) {
                Err(e) if e.ack == ACK_FLUX_UNDERFLOW && tries < 5 => tries += 1,
                r => return r,
            }
        }
    }

    fn write_flux_once(&mut self, data: &[u8]) -> Result<(), Error> {
        // Cue at index, terminate at index: exactly one revolution.
        self.unit.cmd(&[cmd::WRITE_FLUX, 4, 1, 1])?;
        self.unit.port.write_all(data)?;
        let mut sync = [0u8];
        self.unit
            .port
            .read_exact(&mut sync, Duration::from_secs(10))?;
        self.unit.cmd(&[cmd::GET_FLUX_STATUS, 2])
    }

    /// Erase the current track for `ticks` sample ticks (a bit over one revolution).
    pub fn erase(&mut self, ticks: u32) -> Result<(), Error> {
        let mut c = vec![cmd::ERASE_FLUX, 6];
        c.extend_from_slice(&ticks.to_le_bytes());
        self.unit.cmd(&c)?;
        let mut sync = [0u8];
        self.unit
            .port
            .read_exact(&mut sync, Duration::from_secs(10))?;
        self.unit.cmd(&[cmd::GET_FLUX_STATUS, 2])
    }

    /// Sample the current track for `ticks` sample ticks, starting at once (no
    /// index cue) – see [`Flux::spliced`].
    pub fn read_window(&mut self, ticks: u32) -> Result<Flux, Error> {
        let mut tries = 0;
        loop {
            match self.read_stream(ticks, 0) {
                Err(e) if e.ack == ACK_FLUX_OVERFLOW && tries < 5 => tries += 1,
                r => return r,
            }
        }
    }

    fn read_flux_once(&mut self, revs: u16) -> Result<Flux, Error> {
        // ticks 0 = until the index count
        self.read_stream(0, revs + 1)
    }

    fn read_stream(&mut self, ticks: u32, max_index: u16) -> Result<Flux, Error> {
        self.stream(ticks, max_index, &mut |_, _| {})
    }

    /// Send a flux read command (`ticks` long, or up to `max_index` index pulses)
    /// without collecting the stream – with [`Drive::stream_read`] and
    /// [`Drive::abort_stream`] (live streaming).
    pub fn begin_stream(&mut self, ticks: u32, max_index: u16) -> Result<(), Error> {
        let mut c = vec![cmd::READ_FLUX, 8];
        c.extend_from_slice(&ticks.to_le_bytes());
        c.extend_from_slice(&max_index.to_le_bytes());
        self.unit.cmd(&c)
    }

    /// After a stream's end marker: the unit's verdict on it (overflow etc.).
    pub fn end_stream(&mut self) -> Result<(), Error> {
        self.unit.cmd(&[cmd::GET_FLUX_STATUS, 2])
    }

    /// Raw stream bytes as they come (0 = nothing within `timeout`).
    pub fn stream_read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, Error> {
        Ok(self.unit.port.read_some(buf, timeout)?)
    }

    /// Stop a running stream (clear comms resets the unit's command state), then
    /// select the drive and start its motor again.
    pub fn abort_stream(&mut self) -> Result<(), Error> {
        self.unit.port.clear_comms()?;
        // Stream bytes still in flight can arrive even after the next command (the
        // host tools never abort a stream; it works, but a last piece of the stream
        // sometimes comes late). Resync: ask GET_INFO and skip everything before its
        // known answer – stream bytes never hold 00 00, the answer starts with it.
        self.unit.port.write_all(&[cmd::GET_INFO, 3, 0])?;
        let mut want = vec![cmd::GET_INFO, 0];
        want.extend_from_slice(&self.unit.info_raw);
        let mut got: Vec<u8> = Vec::new();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(600);
        let mut buf = [0u8; 4096];
        loop {
            if got.len() >= want.len() && got[got.len() - want.len()..] == want[..] {
                break;
            }
            if std::time::Instant::now() > until {
                return Err("Greaseweazle: no answer after a stream abort"
                    .to_string()
                    .into());
            }
            // Byte by byte near the end, so nothing after the answer is consumed.
            let room = want.len().saturating_sub(
                (1..=want.len().min(got.len()))
                    .rev()
                    .find(|&k| got[got.len() - k..] == want[..k])
                    .unwrap_or(0),
            );
            let n = self.unit.port.read_some(
                &mut buf[..room.max(1)],
                std::time::Duration::from_millis(20),
            )?;
            got.extend_from_slice(&buf[..n]);
        }
        let sel = self.sel;
        self.unit.setup(sel)
    }

    /// A flux read like [`Drive::read_window`], telling `on` the arrival time and
    /// size of every chunk of the stream.
    pub fn stream(
        &mut self,
        ticks: u32,
        max_index: u16,
        on: &mut dyn FnMut(std::time::Instant, usize),
    ) -> Result<Flux, Error> {
        self.begin_stream(ticks, max_index)?;
        let mut data = Vec::with_capacity(1 << 20);
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = self.unit.port.read_some(&mut buf, TIMEOUT)?;
            if n == 0 {
                return Err("Greaseweazle: flux stream stalled".to_string().into());
            }
            on(std::time::Instant::now(), n);
            data.extend_from_slice(&buf[..n]);
            if data.last() == Some(&0) {
                break;
            }
        }
        self.unit.cmd(&[cmd::GET_FLUX_STATUS, 2])?;
        let (flux, index) = decode_flux(&data)?;
        Ok(Flux {
            flux,
            index,
            freq: self.unit.info.sample_freq,
        })
    }
}

/// Length of the flux pattern matched one revolution later ([`Flux::spliced`]), µs:
/// longer than a sector (11.8 ms in zone 0), so it always holds a sector header –
/// blank formatted sectors are periodic over shorter spans.
const SPLICE_MATCH: u64 = 14_000;
/// How far the revolution may differ from the estimate, µs (±1 %).
const SPLICE_SLACK: u64 = 2000;
/// Window to read for a spliced revolution: estimate + slack + match + margin.
pub fn splice_window(rev_est: u64, freq: u32) -> u32 {
    let us = freq as u64 / 1_000_000;
    (rev_est + (SPLICE_SLACK + SPLICE_MATCH + 500) * us) as u32
}

/// A revolution read through the Greaseweazle as a track for the emulated 1541:
/// [`FluxTrack::from_times`] + [`equalize`].
pub fn track_of(times: impl IntoIterator<Item = u64>, rev: u64, zone: u8) -> FluxTrack {
    equalize(&FluxTrack::from_times(times, rev, zone))
}

/// Share of an interval's deviation from whole cells that [`equalize`] keeps.
const EQ_KEEP: f64 = 1.0 / 3.0;

/// The drive at the Greaseweazle reads with its own head and amplifier: on KC's
/// JA-551 neighbouring transitions pull each other (peak shift), 2-cell intervals of
/// a 1541-written disk measure 1.6-1.8 cells and 3-cell ones 2.7. That still decodes
/// unambiguously (the 1541's threshold is at 1.5/2.5), but the 1541's BYTE READY
/// pulse ends at the next transition: after a 0 bit closed by such a short interval
/// it lasts under one drive cycle and the VIA/CPU miss the byte (the DOS then reads
/// shifted data – 23 READ ERROR). A 1541 reading the disk with its own head sees its
/// own, milder peak shift. So the intervals of up to 3 cells are pulled towards
/// whole cells of a locally tracked cell length (keeping [`EQ_KEEP`] of the
/// deviation); longer gaps (syncs end in 1-cell runs, unformatted noise) and the
/// track length stay as read. Sector contents, sync lengths, density changes and
/// the bit count do not change.
pub fn equalize(t: &FluxTrack) -> FluxTrack {
    let f = &t.flux;
    let n = f.len();
    if n < 16 || t.cells == 0 {
        return t.clone();
    }
    let rev = badline_core::media::REV as f64;
    let nominal = rev / t.cells as f64;
    let gap = |i: usize| {
        if i + 1 < n {
            (f[i + 1] - f[i]) as f64
        } else {
            (f[0] + badline_core::media::REV - f[i]) as f64
        }
    };
    // Local cell length = length / cells over a sliding stretch (two slow averages).
    // Peak shift keeps the sum of neighbouring intervals, so this is unbiased –
    // averaging interval / cells per interval is not (1-cell intervals measure long
    // and pulled the estimate up until 3-cell intervals rounded to 2). Two passes, so
    // the start sees the end's estimate (the track is a loop).
    let (mut len, mut cells) = (nominal * 2.0, 2.0);
    let mut out = vec![0f64; n];
    for pass in 0..2 {
        for (i, o) in out.iter_mut().enumerate() {
            let g = gap(i);
            let cell = (len / cells).clamp(nominal * 0.85, nominal * 1.15);
            let k = (g / cell).round().max(1.0);
            if (0.6..3.4).contains(&(g / cell)) {
                len += (g - len) / 32.0;
                cells += (k - cells) / 32.0;
                if pass == 1 {
                    *o = k * cell + (g - k * cell) * EQ_KEEP;
                }
            } else if pass == 1 {
                *o = g;
            }
        }
    }
    let scale = rev / out.iter().sum::<f64>();
    let mut flux = Vec::with_capacity(n);
    let mut p = f[0] as f64;
    for g in out {
        let a = (p.round() as u64 % badline_core::media::REV as u64) as u32;
        flux.push(a);
        p += g * scale;
    }
    flux.sort_unstable();
    flux.dedup();
    FluxTrack {
        flux: Arc::new(flux),
        cells: t.cells,
    }
}

/// Decoded flux: absolute times of transitions and index pulses in sample ticks
/// from the start of the stream.
#[derive(Clone, Debug, Default)]
pub struct Flux {
    pub flux: Vec<u64>,
    pub index: Vec<u64>,
    pub freq: u32,
}

impl Flux {
    /// Full revolutions in the sample.
    pub fn revolutions(&self) -> usize {
        self.index.len().saturating_sub(1)
    }

    /// Revolution `k`: transition times from its index pulse and its length.
    pub fn revolution(&self, k: usize) -> Option<(Vec<u64>, u64)> {
        let (&a, &b) = (self.index.get(k)?, self.index.get(k + 1)?);
        let lo = self.flux.partition_point(|&t| t < a);
        let hi = self.flux.partition_point(|&t| t < b);
        Some((self.flux[lo..hi].iter().map(|&t| t - a).collect(), b - a))
    }

    /// Revolution `k` as a badline half-track of speed zone `zone`.
    pub fn track(&self, k: usize, zone: u8) -> Option<FluxTrack> {
        let (times, rev) = self.revolution(k)?;
        Some(track_of(times, rev, zone))
    }

    /// One revolution from a window that started anywhere ([`Drive::read_window`]
    /// of a bit more than a revolution): the exact revolution length comes from
    /// matching the first `SPLICE_MATCH` of the window with the same flux one turn
    /// later, then every transition gets its angle from the index pulse in the
    /// window (wrapping at the revolution). `None` when that match is not clear
    /// (blank, unformatted or periodic flux) – read index to index then. Returns
    /// the transition times from the index and the revolution length.
    pub fn spliced(&self, rev_est: u64) -> Option<(Vec<u64>, u64)> {
        let f = &self.flux;
        let &index = self.index.first()?;
        let ms = self.freq as u64 / 1000;
        let (window, slack) = (SPLICE_MATCH * ms / 1000, SPLICE_SLACK * ms / 1000);
        let tol = self.freq as u64 / 2_500_000; // 0.4 µs
        let a0 = *f.first()?;
        let a: Vec<u64> = f.iter().copied().take_while(|&t| t < a0 + window).collect();
        if a.len() < 200 {
            return None;
        }
        let lo = f.partition_point(|&t| t < a0 + rev_est - slack);
        let hi = f.partition_point(|&t| t <= a0 + rev_est + slack);
        // Candidate k: how many intervals in a row equal the window's intervals
        // (intervals, not times – a slow speed drift cancels out).
        let run = |k: usize| {
            (1..a.len())
                .take_while(|&i| {
                    f.get(k + i)
                        .is_some_and(|&x| (x - f[k + i - 1]).abs_diff(a[i] - a[i - 1]) <= tol)
                })
                .count()
        };
        let (mut best, mut second) = ((0usize, 0usize), 0usize);
        for k in lo..hi {
            let n = run(k);
            if n > best.0 {
                second = second.max(best.0);
                best = (n, k);
            } else {
                second = second.max(n);
            }
        }
        let (n, k) = best;
        // The whole window must match in sequence, and nothing else may come close.
        if n + 1 < a.len() || second * 10 > a.len() * 9 {
            return None;
        }
        // Cut at a matched transition: its second pass is exactly one revolution
        // later, so the intervals across the cut are the real ones (a mean over the
        // window would be off by the speed drift inside it).
        let m = 16;
        let (cut, rev) = (a[m], f[k + m] - a[m]);
        let mut times: Vec<u64> = f
            .iter()
            .filter(|&&t| t >= cut && t < cut + rev)
            .map(|&t| (t + rev - index % rev) % rev)
            .collect();
        times.sort_unstable();
        Some((times, rev))
    }

    /// Rotation speed of revolution `k` in RPM.
    pub fn rpm(&self, k: usize) -> Option<f64> {
        let (_, rev) = self.revolution(k)?;
        Some(60.0 * self.freq as f64 / rev as f64)
    }
}

/// Decode a whole flux stream: transition times and index pulse times in ticks.
pub fn decode_flux(data: &[u8]) -> Result<(Vec<u64>, Vec<u64>), String> {
    let mut d = FluxDecoder::default();
    if !d.feed(data)? {
        return Err("flux stream without end marker".into());
    }
    Ok((d.flux, d.index))
}

/// Flux stream decoder that takes the stream in pieces as they arrive (an
/// opcode split between two pieces waits for the rest).
#[derive(Clone, Debug, Default)]
pub struct FluxDecoder {
    /// Transition times in ticks from the stream start.
    pub flux: Vec<u64>,
    /// Index pulse times.
    pub index: Vec<u64>,
    /// Time of the last transition.
    now: u64,
    /// Ticks since then not yet closed by a transition.
    pending: u64,
    /// Bytes of an unfinished opcode.
    rest: Vec<u8>,
    done: bool,
}

impl FluxDecoder {
    /// Ticks covered so far (up to the last transition or space).
    pub fn time(&self) -> u64 {
        self.now + self.pending
    }

    /// Take the next piece; true once the end marker was seen.
    pub fn feed(&mut self, piece: &[u8]) -> Result<bool, String> {
        if self.done {
            return Ok(true);
        }
        let mut data = std::mem::take(&mut self.rest);
        data.extend_from_slice(piece);
        let get28 = |b: &[u8]| -> u64 {
            ((b[0] as u64 & 0xFE) >> 1)
                | ((b[1] as u64 & 0xFE) << 6)
                | ((b[2] as u64 & 0xFE) << 13)
                | ((b[3] as u64 & 0xFE) << 20)
        };
        let mut i = 0;
        while i < data.len() {
            let b = data[i];
            let need = match b {
                0..250 => 1,
                255 => 6,
                _ => 2,
            };
            if i + need > data.len() {
                break;
            }
            match b {
                0 => {
                    self.done = true;
                    return Ok(true);
                }
                255 => {
                    let v = get28(&data[i + 2..i + 6]);
                    match data[i + 1] {
                        OP_INDEX => self.index.push(self.now + self.pending + v),
                        OP_SPACE => self.pending += v,
                        OP_ASTABLE => {}
                        op => return Err(format!("bad opcode {op} in flux stream")),
                    }
                }
                1..250 => {
                    self.now += self.pending + b as u64;
                    self.pending = 0;
                    self.flux.push(self.now);
                }
                _ => {
                    self.now +=
                        self.pending + 250 + (b as u64 - 250) * 255 + data[i + 1] as u64 - 1;
                    self.pending = 0;
                    self.flux.push(self.now);
                }
            }
            i += need;
        }
        self.rest = data[i..].to_vec();
        Ok(false)
    }
}

/// Encode flux intervals for WriteFlux (the inverse of [`decode_flux`], as the host
/// tools write it): long gaps (> 150 µs) become a Space plus an "astable" no-flux
/// run, a sacrificial last interval makes sure the real last one is written in full.
pub fn encode_flux(intervals: &[u64], freq: u32) -> Vec<u8> {
    let nfa_thresh = (150e-6 * freq as f64).round() as u64;
    let nfa_period = (1.25e-6 * freq as f64).round() as u64;
    let dummy = (100e-6 * freq as f64).round() as u64;
    let mut d = Vec::with_capacity(intervals.len() + 16);
    let put28 = |d: &mut Vec<u8>, x: u64| {
        d.push(1 | ((x << 1) & 255) as u8);
        d.push(1 | ((x >> 6) & 255) as u8);
        d.push(1 | ((x >> 13) & 255) as u8);
        d.push(1 | ((x >> 20) & 255) as u8);
    };
    for &v in intervals.iter().chain(std::iter::once(&dummy)) {
        if v == 0 {
            continue;
        } else if v < 250 {
            d.push(v as u8);
        } else if v > nfa_thresh {
            d.push(255);
            d.push(OP_SPACE);
            put28(&mut d, v);
            d.push(255);
            d.push(OP_ASTABLE);
            put28(&mut d, nfa_period);
        } else {
            let high = (v - 250) / 255;
            if high < 5 {
                d.push(250 + high as u8);
                d.push(1 + ((v - 250) % 255) as u8);
            } else {
                d.push(255);
                d.push(OP_SPACE);
                put28(&mut d, v - 249);
                d.push(249);
            }
        }
    }
    d.push(0);
    d
}

/// A badline half-track as write intervals for one revolution of `rev` sample
/// ticks (the drive's measured revolution, so the track fills the circle): the gap
/// from the index to the first transition, between transitions, and from the last
/// one to the end. `None` for a track without flux (erase it instead).
pub fn track_intervals(t: &FluxTrack, rev: u64) -> Option<Vec<u64>> {
    use badline_core::media::REV;
    if t.flux.is_empty() {
        return None;
    }
    let at = |a: u32| a as u64 * rev / REV as u64;
    let mut out = Vec::with_capacity(t.flux.len() + 1);
    let mut last = 0;
    for &a in t.flux.iter() {
        let x = at(a);
        out.push(x - last);
        last = x;
    }
    out.push(rev - last);
    Some(out)
}

/// What to read from a C64 disk.
#[derive(Clone, Debug)]
pub struct ReadOpts {
    /// Badline half-track positions (0 = track 1) to read.
    pub positions: Vec<usize>,
    /// The drive steps 96 tracks per inch (1.2 MB drive: half-tracks reachable),
    /// 48 (360 KB drive: one cylinder per whole track); `None` = detect from the disk.
    pub tpi96: Option<bool>,
    /// Revolutions to sample per position.
    pub revs: u16,
}

impl Default for ReadOpts {
    fn default() -> Self {
        ReadOpts {
            positions: (0..HALF_TRACKS).collect(),
            tpi96: None,
            revs: 2,
        }
    }
}

/// Progress of [`read_disk`] per position read.
pub struct TrackRead<'a> {
    pub half: usize,
    pub flux: &'a Flux,
    pub track: &'a FluxTrack,
}

/// The disk's track layout from the sector headers at cylinder 2: track 2 there =
/// two cylinders per track (a 1541 disk on a 96 TPI drive), track 3 = one cylinder
/// per track – a 48 TPI drive, *or* a disk written on a 96 TPI drive without double
/// stepping (`gw write x.d64` without `--tracks step=2`), which no 1541 can read.
/// This measures the disk, not the drive. `None` when neither decodes (unformatted
/// or non-standard disk).
pub fn detect_tpi(drive: &mut Drive) -> Result<Option<bool>, Error> {
    drive.seek(2, 0)?;
    let flux = drive.read_flux(1)?;
    let good = |track: u8| {
        flux.track(0, speed_zone(track))
            .map(|t| {
                d64::read_sectors(&t, track)
                    .iter()
                    .filter(|s| s.is_some())
                    .count()
            })
            .unwrap_or(0)
    };
    let (t2, t3) = (good(2), good(3));
    Ok(match (t2, t3) {
        (0, 0) => None,
        _ => Some(t2 >= t3),
    })
}

/// Read a C64 disk (side 0). Half-track positions a 48 TPI drive cannot reach are
/// skipped; reading stops at the first cylinder the drive refuses. Returns the disk
/// and whether the drive stepped at 96 TPI.
pub fn read_disk(
    drive: &mut Drive,
    opts: &ReadOpts,
    mut progress: impl FnMut(TrackRead),
) -> Result<(Disk, bool), String> {
    let tpi96 = match opts.tpi96 {
        Some(t) => t,
        None => detect_tpi(drive)?.ok_or(
            "cannot tell the drive's track pitch from this disk (no standard sectors \
             on track 2/3): pass --tpi 48 or --tpi 96",
        )?,
    };
    let mut disk = Disk::blank();
    for &half in &opts.positions {
        if half >= HALF_TRACKS || (!tpi96 && half % 2 == 1) {
            continue;
        }
        let cyl = if tpi96 { half } else { half / 2 } as i16;
        match drive.seek(cyl, 0) {
            Err(e) if e.ack == 11 => break, // beyond the drive's last cylinder
            r => r?,
        }
        let flux = drive.read_flux(opts.revs)?;
        if flux.revolutions() == 0 {
            return Err(format!(
                "track {}: no full revolution sampled",
                half as f32 / 2.0 + 1.0
            ));
        }
        let track = flux
            .track(0, speed_zone((half / 2 + 1) as u8))
            .expect("one revolution");
        progress(TrackRead {
            half,
            flux: &flux,
            track: &track,
        });
        disk.tracks[half] = track;
    }
    drive.seek(0, 0).map_err(String::from)?;
    disk.write_protect = drive.write_protected().unwrap_or(false);
    Ok((disk, tpi96))
}

/// Parse a track list like "1-35", "18", "1-40,18.5" (whole and half tracks,
/// 1-based) into half-track positions. `halves` also adds the half-track after
/// each whole track of a range.
pub fn parse_tracks(spec: &str, halves: bool) -> Result<Vec<usize>, String> {
    let pos = |s: &str| -> Result<usize, String> {
        let t: f64 = s.trim().parse().map_err(|_| format!("bad track {s:?}"))?;
        let h = (t - 1.0) * 2.0;
        if h < 0.0 || h.fract() != 0.0 || h as usize >= HALF_TRACKS {
            return Err(format!("track {s} out of range (1-42.5, steps of .5)"));
        }
        Ok(h as usize)
    };
    let mut out = Vec::new();
    for part in spec.split(',').filter(|p| !p.trim().is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (pos(a)?, pos(b)?);
                if a > b {
                    return Err(format!("bad range {part:?}"));
                }
                let end = if halves {
                    (b + 1).min(HALF_TRACKS - 1)
                } else {
                    b
                };
                out.extend((a..=end).filter(|h| halves || h % 2 == a % 2));
            }
            None => out.push(pos(part)?),
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Peak shift as the JA-551 shows it (each transition pushed away from its
    /// closer neighbour) on a real 1541 track: `equalize` keeps every sector and the
    /// bit count and pulls 2/3-cell intervals back towards whole cells.
    #[test]
    fn equalize_undoes_peak_shift_without_changing_data() {
        let payload: Vec<u8> = (0..6000u32).map(|i| (i * 37 % 251) as u8).collect();
        let img = d64::build("EQ", b"01", &[("DATA", &payload)]).unwrap();
        let disk = Disk::from_image(&img).unwrap();
        let clean = &disk.tracks[34]; // track 18
        let cell = badline_core::media::REV as f64 / clean.cells as f64;
        let f = &clean.flux;
        let n = f.len();
        let rev = badline_core::media::REV as f64;
        let at = |i: usize| f[i % n] as f64 + if i >= n { rev } else { 0.0 };
        let mut shifted: Vec<u32> = (0..n)
            .map(|i| {
                let prev = at(i + n) - at(i + n - 1);
                let next = at(i + 1) - at(i);
                let push = 0.2 * cell * cell * (1.0 / prev - 1.0 / next);
                ((f[i] as f64 + push).rem_euclid(rev)) as u32
            })
            .collect();
        shifted.sort_unstable();
        let raw = FluxTrack {
            flux: Arc::new(shifted),
            cells: clean.cells,
        };
        let eq = equalize(&raw);
        // Worst distance from whole cells of intervals between 1.5 and 3.5 cells.
        let worst = |t: &FluxTrack| {
            t.flux
                .windows(2)
                .map(|w| (w[1] - w[0]) as f64 / cell)
                .filter(|c| (1.5..3.5).contains(c))
                .map(|c| (c - c.round()).abs())
                .fold(0.0, f64::max)
        };
        assert!(
            worst(&raw) > 0.2,
            "the test shift is too weak: {}",
            worst(&raw)
        );
        assert!(
            worst(&eq) < worst(&raw) * 0.5,
            "{} -> {}",
            worst(&raw),
            worst(&eq)
        );
        assert_eq!(eq.flux.len(), raw.flux.len());
        assert_eq!(eq.to_bits(0, false).bits, clean.to_bits(0, false).bits);
        let sectors = |t: &FluxTrack| d64::read_sectors(t, 18);
        assert_eq!(sectors(&eq), sectors(clean));
        assert_eq!(sectors(&raw), sectors(clean));
    }

    /// Encode intervals the way the firmware does (and the host tools' writer).
    fn encode(intervals: &[u64], index_after: &[(usize, u64)]) -> Vec<u8> {
        let mut d = Vec::new();
        let put28 = |d: &mut Vec<u8>, x: u64| {
            d.push(1 | ((x << 1) & 255) as u8);
            d.push(1 | ((x >> 6) & 255) as u8);
            d.push(1 | ((x >> 13) & 255) as u8);
            d.push(1 | ((x >> 20) & 255) as u8);
        };
        for (k, &v) in intervals.iter().enumerate() {
            for &(at, off) in index_after {
                if at == k {
                    d.push(255);
                    d.push(OP_INDEX);
                    put28(&mut d, off);
                }
            }
            if v < 250 {
                d.push(v as u8);
            } else if v < 1525 {
                let high = (v - 250) / 255;
                d.push(250 + high as u8);
                d.push(1 + ((v - 250) % 255) as u8);
            } else {
                d.push(255);
                d.push(OP_SPACE);
                put28(&mut d, v - 249);
                d.push(249);
            }
        }
        d.push(0);
        d
    }

    #[test]
    fn decodes_all_interval_forms_and_index_pulses() {
        let iv = [5, 249, 250, 251, 1000, 1524, 1525, 100_000, 7];
        // Index 3 ticks into interval 2 (after transition 1).
        let data = encode(&iv, &[(2, 3), (8, 0)]);
        let (flux, index) = decode_flux(&data).unwrap();
        let mut t = 0;
        let abs: Vec<u64> = iv
            .iter()
            .map(|v| {
                t += v;
                t
            })
            .collect();
        assert_eq!(flux, abs);
        assert_eq!(index, vec![abs[1] + 3, abs[7]]);
        // The same stream in pieces of every size, split anywhere.
        for size in 1..8 {
            let mut d = FluxDecoder::default();
            let mut done = false;
            for piece in data.chunks(size) {
                assert!(!done);
                done = d.feed(piece).unwrap();
            }
            assert!(done);
            assert_eq!(
                (d.flux, d.index),
                (flux.clone(), index.clone()),
                "pieces of {size}"
            );
        }
    }

    #[test]
    fn encode_is_the_inverse_of_decode() {
        let iv = [5u64, 249, 250, 251, 1000, 1524, 1525, 9000, 7];
        let freq = 72_000_000;
        let (flux, _) = decode_flux(&encode_flux(&iv, freq)).unwrap();
        let mut t = 0;
        let abs: Vec<u64> = iv
            .iter()
            .chain(std::iter::once(&7200)) // the sacrificial last interval
            .map(|v| {
                t += v;
                t
            })
            .collect();
        assert_eq!(flux, abs);
    }

    #[test]
    fn track_intervals_fill_the_revolution() {
        use badline_core::media::REV;
        let t = FluxTrack {
            flux: vec![REV / 4, REV / 2, REV - 1].into(),
            cells: 0,
        };
        let iv = track_intervals(&t, 14_400_000).unwrap();
        assert_eq!(iv.iter().sum::<u64>(), 14_400_000);
        assert_eq!(iv[0], 3_600_000);
        assert!(track_intervals(&FluxTrack::default(), 1).is_none());
    }

    #[test]
    fn revolution_cuts_at_index_pulses() {
        let f = Flux {
            flux: vec![10, 20, 30, 40, 50, 60],
            index: vec![15, 45],
            freq: 72_000_000,
        };
        assert_eq!(f.revolution(0), Some((vec![5, 15, 25], 30)));
        assert_eq!(f.revolution(1), None);
        let t = f.track(0, 3).unwrap();
        // 5/30, 15/30, 25/30 of a revolution.
        assert_eq!(*t.flux, vec![533_333, 1_600_000, 2_666_667]);
    }

    #[test]
    fn track_lists() {
        assert_eq!(parse_tracks("1-3", false).unwrap(), vec![0, 2, 4]);
        assert_eq!(parse_tracks("1-3", true).unwrap(), vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(parse_tracks("18,1.5", false).unwrap(), vec![1, 34]);
        assert_eq!(parse_tracks("42.5", true).unwrap(), vec![83]);
        assert!(parse_tracks("43", false).is_err());
        assert!(parse_tracks("1.25", false).is_err());
    }

    #[test]
    fn drive_letters() {
        assert_eq!(
            DriveSel::parse("a").unwrap(),
            DriveSel {
                shugart: false,
                unit: 0
            }
        );
        assert_eq!(
            DriveSel::parse("2").unwrap(),
            DriveSel {
                shugart: true,
                unit: 2
            }
        );
        assert!(DriveSel::parse("C").is_err());
    }

    /// A track pattern (GCR-like: intervals of 1-3 cells, a header-like marker
    /// per "sector"), sampled from an arbitrary phase with the speed drifting.
    #[test]
    fn spliced_revolution_matches_the_track() {
        let freq = 72_000_000u32;
        let cell = 230u64; // ~3.2 µs
        let mut seed = 12345u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            seed >> 16
        };
        // One revolution of angles (ticks at nominal speed).
        let rev0 = freq as u64 / 5;
        let mut track = Vec::new();
        let mut t = 0;
        while t < rev0 - 4 * cell {
            t += cell * (1 + (rnd() % 3) as u64);
            track.push(t);
        }
        for start_frac in [0.13, 0.5, 0.97] {
            // Stream: from `start` for a splice window; revolution k lasts
            // rev0 + 700·k ticks (drift).
            let start = (rev0 as f64 * start_frac) as u64;
            let window = splice_window(rev0, freq) as u64;
            let (mut flux, mut index) = (Vec::new(), Vec::new());
            for k in 0..3u64 {
                let base = k * rev0 + 700 * k * k / 2;
                let scale = (rev0 + 700 * k) as f64 / rev0 as f64;
                let to_stream = |a: u64| (base + (a as f64 * scale) as u64).checked_sub(start);
                if let Some(i) = to_stream(0).filter(|&i| i < window) {
                    index.push(i);
                }
                for &a in &track {
                    if let Some(x) = to_stream(a).filter(|&x| x < window) {
                        flux.push(x);
                    }
                }
            }
            let f = Flux { flux, index, freq };
            let (times, rev) = f.spliced(rev0).expect("splice found");
            // Every transition back at its angle (scaled to the measured turn).
            assert_eq!(times.len(), track.len(), "start {start_frac}");
            for (got, want) in times.iter().zip(&track) {
                let want = (*want as f64 * rev as f64 / rev0 as f64) as u64;
                assert!(
                    got.abs_diff(want) < 800,
                    "start {start_frac}: {got} vs {want}"
                );
            }
        }
    }

    #[test]
    fn periodic_flux_is_not_spliced() {
        let freq = 72_000_000u32;
        let window = splice_window(freq as u64 / 5, freq) as u64;
        let flux: Vec<u64> = (1..window / 460).map(|i| i * 460).collect();
        let f = Flux {
            flux,
            index: vec![5000],
            freq,
        };
        assert!(f.spliced(freq as u64 / 5).is_none());
    }
}
