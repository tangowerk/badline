//! Display test report (M13 S3b): what was measured and judged in the display
//! setup, as a ZIP with `report.json`, a readable `summary.txt` and the raw
//! present logs of the test assistant. No personal data: no host or user names, no
//! paths, serial numbers removed from the EDID and the monitor description.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::setup::Assistant;
use super::sync::DisplaySync;
use crate::timing::presentlog::{HEADER, Report};

/// Host facts the sync does not know.
pub struct Host {
    pub adapter: String,
    pub feedback: bool,
    pub edid: Option<Vec<u8>>,
    pub audio_rate: u32,
    pub audio_fill: usize,
    pub underruns: u64,
}

/// EDID with the serial number zeroed: the ID serial (bytes 12-15) and any
/// serial-number descriptor ($FF). The checksum is left as it was.
pub fn anonymise_edid(edid: &[u8]) -> Vec<u8> {
    let mut e = edid.to_vec();
    if e.len() >= 128 {
        e[12..16].fill(0);
        for i in 0..4 {
            let d = 54 + 18 * i;
            if e[d..d + 3] == [0, 0, 0] && e[d + 3] == 0xFF {
                e[d + 5..d + 18].fill(0);
            }
        }
    }
    e
}

/// Monitor description without serial-number-like tokens (six or more digits).
pub fn anonymise_description(s: &str) -> String {
    s.split_whitespace()
        .filter(|t| t.chars().filter(char::is_ascii_digit).count() < 6)
        .collect::<Vec<_>>()
        .join(" ")
}

fn hex(b: &[u8]) -> String {
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// UTC civil time from Unix seconds: (year, month, day, hour, minute, second).
fn civil(secs: u64) -> (i64, u8, u8, u8, u8, u8) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        m as u8,
        d as u8,
        (rem / 3600) as u8,
        (rem / 60 % 60) as u8,
        (rem % 60) as u8,
    )
}

/// UTC date and time from Unix seconds: (`YYYY-MM-DD`, `HH:MM:SS`).
pub(super) fn utc(secs: u64) -> (String, String) {
    let (y, m, d, hh, mm, ss) = civil(secs);
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{hh:02}:{mm:02}:{ss:02}"),
    )
}

pub(super) fn os_name() -> String {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut s = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
    #[cfg(target_os = "linux")]
    {
        if let Some(name) = std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                    .map(|v| v.trim_matches('"').to_string())
            })
        {
            let _ = write!(s, " · {name}");
        }
        if let Ok(k) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
            let _ = write!(s, " · kernel {}", k.trim());
        }
    }
    s
}

fn report_json(r: &Report) -> Value {
    json!({
        "verdict": r.verdict.to_string(),
        "images": r.images,
        "span_s": r.span,
        "flips": r.flips,
        "interval_ms": r.interval_ms,
        "jitter_ms": r.jitter_ms,
        "held_too_long": r.missed,
        "frames": r.frames,
        "frame_hz": r.frame_hz,
        "repeats": r.repeats,
        "skipped": r.skipped,
        "backwards": r.backwards,
        "blended": r.blended,
        "onset_rms_ms": r.onset_rms_ms,
        "onset_max_ms": r.onset_max_ms,
        "motion_rms_frames": r.motion_rms,
        "latency_ms": r.latency_ms,
        "discarded": r.discarded,
    })
}

/// The report: JSON, summary text, and files for the present logs.
pub fn build(
    s: &DisplaySync,
    assistant: Option<&Assistant>,
    host: &Host,
    unix_secs: u64,
) -> (Value, String, Vec<(String, Vec<u8>)>) {
    let (date, time) = utc(unix_secs);
    let d = s.decision();
    let tel = s.telemetry(host.audio_fill);
    let facts = s.facts();
    let display = s.display().map(|dp| {
        let o = &dp.output;
        json!({
            "connector": o.name,
            "description": anonymise_description(&o.description),
            "source": o.source,
            "size": [o.w, o.h],
            "refresh_hz": o.refresh,
            "modes": o.modes,
            "vrr_setting": format!("{:?}", o.vrr_setting),
            "vrr_active": o.vrr_active,
            "os_vrr_range": dp.os_vrr,
            "edid": dp.edid.as_ref().map(|e| json!({
                "name": e.name,
                "range_hz": e.range,
                "freesync_hz": e.freesync,
                "timings": e.timings.len(),
            })),
        })
    });
    let edid_hex = host.edid.as_deref().map(|e| hex(&anonymise_edid(e)));
    let overshoot = s.overshoot();
    let mut logs = Vec::new();
    let assistant_j = assistant.map(|a| assistant_json(a, &mut logs));
    let json = json!({
        "badline": env!("CARGO_PKG_VERSION"),
        "date_utc": format!("{date}T{time}Z"),
        "os": os_name(),
        "gpu": host.adapter,
        "presentation_feedback": host.feedback,
        "target_hz": facts.target.hz,
        "display": display,
        "edid_hex_serial_zeroed": edid_hex,
        "facts": {
            "refresh_hz": facts.refresh,
            "vrr_range_hz": facts.vrr.map(|r| [r.min, r.max]),
            "fullscreen": facts.fullscreen,
            "modes_hz": facts.modes,
            "failed": facts.failed.iter().map(|k| k.name()).collect::<Vec<_>>(),
        },
        "strategy": {
            "running": d.to_string(),
            "automatic": s.auto_decision().to_string(),
            "override": s.override_kind().map(|k| k.name()),
            "candidates": s.candidates().iter().map(|c| c.to_string()).collect::<Vec<_>>(),
            "speed": d.speed,
        },
        "telemetry": {
            "display_hz": tel.display_hz,
            "interval_ms": tel.interval_ms,
            "jitter_ms": tel.jitter_ms,
            "speed_dev": tel.speed_dev,
            "margin_ms": tel.margin_ms,
            "late": tel.late,
            "slips": tel.slips,
            "presented": tel.presented.map(|p| json!({
                "hz": p.hz, "interval_ms": p.interval_ms, "jitter_ms": p.jitter_ms,
                "vsync": p.vsync, "hw_clock": p.hw_clock, "reported_hz": p.reported_hz,
                "discarded": p.discarded,
            })),
            "overshoot_ms": overshoot.map(|o| json!({
                "frames": o.frames, "p50": o.p50 * 1e3, "p99": o.p99 * 1e3, "max": o.max * 1e3,
            })),
        },
        "audio": {
            "rate": host.audio_rate,
            "fill": host.audio_fill,
            "underruns": host.underruns,
        },
        "assistant": assistant_j,
    });
    let summary = summary(&json, assistant);
    (json, summary, logs)
}

fn assistant_json(a: &Assistant, logs: &mut Vec<(String, Vec<u8>)>) -> Value {
    let steps: Vec<Value> = a
        .results
        .iter()
        .map(|r| {
            let name = format!("logs/{}.tsv", r.tag.replace('/', "_"));
            let mut tsv = String::from(HEADER);
            tsv.push('\n');
            for rec in &r.records {
                tsv.push_str(&rec.line());
                tsv.push('\n');
            }
            logs.push((name.clone(), tsv.into_bytes()));
            json!({
                "strategy": r.tag,
                "user": r.seen.map(|v| v.name()),
                "analysis": r.report.as_ref().map(report_json),
                "speed_dev": r.speed_dev,
                "margin_ms": r.margin * 1e3,
                "log": name,
            })
        })
        .collect();
    json!({
        "steps": steps,
        "complete": a.results.len() == a.total && a.results.iter().all(|r| r.seen.is_some()),
        "chosen": a.results.get(a.pick).map(|r| r.tag.clone()),
    })
}

fn summary(j: &Value, assistant: Option<&Assistant>) -> String {
    let mut s = String::new();
    let f = short;
    let _ = writeln!(s, "badline display test report");
    let _ = writeln!(s, "badline {}  ·  {}", f(&j["badline"]), f(&j["date_utc"]));
    let _ = writeln!(s, "OS   {}", f(&j["os"]));
    let _ = writeln!(s, "GPU  {}", f(&j["gpu"]));
    let dp = &j["display"];
    let _ = writeln!(
        s,
        "Display {} {} ({}), {} at {} Hz, VRR setting {} active {}",
        f(&dp["connector"]),
        f(&dp["description"]),
        f(&dp["source"]),
        f(&dp["size"]),
        f(&dp["refresh_hz"]),
        f(&dp["vrr_setting"]),
        f(&dp["vrr_active"])
    );
    let _ = writeln!(
        s,
        "EDID range {} Hz, FreeSync {} Hz",
        f(&dp["edid"]["range_hz"]),
        f(&dp["edid"]["freesync_hz"])
    );
    let fa = &j["facts"];
    let _ = writeln!(
        s,
        "Facts refresh {} Hz, VRR {}, fullscreen {}, modes {}, failed {}",
        f(&fa["refresh_hz"]),
        f(&fa["vrr_range_hz"]),
        f(&fa["fullscreen"]),
        f(&fa["modes_hz"]),
        f(&fa["failed"])
    );
    let st = &j["strategy"];
    let _ = writeln!(
        s,
        "Strategy {} (automatic {}, override {}), candidates {}",
        f(&st["running"]),
        f(&st["automatic"]),
        f(&st["override"]),
        f(&st["candidates"])
    );
    let t = &j["telemetry"];
    let _ = writeln!(
        s,
        "Telemetry display {} Hz, jitter {} ms, speed dev {}, margin {} ms, late {}, slips {}",
        f(&t["display_hz"]),
        f(&t["jitter_ms"]),
        f(&t["speed_dev"]),
        f(&t["margin_ms"]),
        f(&t["late"]),
        f(&t["slips"])
    );
    let _ = writeln!(s, "Presented {}", f(&t["presented"]));
    let _ = writeln!(s, "Overshoot {}", f(&t["overshoot_ms"]));
    let _ = writeln!(s, "Audio {}", f(&j["audio"]));
    if let Some(a) = assistant {
        let _ = writeln!(
            s,
            "\nTest assistant ({} of {} strategies)",
            a.results.len(),
            a.total
        );
        for r in &a.results {
            let _ = writeln!(
                s,
                "\n== {}: user {}",
                r.tag,
                r.seen.map_or("–", |v| v.name())
            );
            if let Some(rep) = &r.report {
                let _ = write!(s, "{rep}");
            }
        }
        if let Some(r) = a.results.get(a.pick) {
            let _ = writeln!(s, "\nChosen: {}", r.tag);
        }
    }
    s
}

/// A JSON value for the summary: strings bare, null as "–", fractions rounded to
/// 3 decimals (the JSON keeps full precision).
fn short(v: &Value) -> String {
    match v {
        Value::Null => "–".to_string(),
        Value::String(x) => x.clone(),
        Value::Number(n) if !n.is_i64() && !n.is_u64() => {
            let x = n.as_f64().unwrap_or(0.0);
            let t = format!("{x:.3}");
            let t = t.trim_end_matches('0').trim_end_matches('.');
            if t == "-0" { "0".into() } else { t.into() }
        }
        Value::Array(a) => format!("[{}]", a.iter().map(short).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{k} {}", short(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.to_string(),
    }
}

/// Write the ZIP into `dir` (created if needed); returns its path.
pub fn write(
    dir: &Path,
    unix_secs: u64,
    json: &Value,
    summary: &str,
    logs: &[(String, Vec<u8>)],
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (date, time) = utc(unix_secs);
    let name = format!(
        "badline-report-{}-{}.zip",
        date.replace('-', ""),
        time.replace(':', "")
    );
    let path = dir.join(name);
    let file = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipWriter::new(file);
    let mut opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    // Entry dates in UTC (ZIP has no time zone; without this they read 1980).
    let (y, mo, d, hh, mm, ss) = civil(unix_secs);
    if let Ok(t) = u16::try_from(y)
        .map_err(|_| ())
        .and_then(|y| zip::DateTime::from_date_and_time(y, mo, d, hh, mm, ss).map_err(|_| ()))
    {
        opts = opts.last_modified_time(t);
    }
    let text = serde_json::to_string_pretty(json).map_err(|e| e.to_string())?;
    let mut files: Vec<(&str, &[u8])> = vec![
        ("report.json", text.as_bytes()),
        ("summary.txt", summary.as_bytes()),
    ];
    for (n, b) in logs {
        files.push((n, b));
    }
    for (n, b) in files {
        z.start_file(n, opts).map_err(|e| e.to_string())?;
        z.write_all(b).map_err(|e| e.to_string())?;
    }
    z.finish().map_err(|e| e.to_string())?;
    Ok(path)
}

/// Show a file (selected) or a folder in the desktop's file manager. Returns
/// false when there is none to ask (Linux without a FreeDesktop `FileManager1`
/// service: `xdg-open` would hand folders to whatever claims them – a terminal on
/// some desktops), so the caller can offer the path instead.
pub fn show_in_file_manager(path: &Path) -> bool {
    let folder = path.is_dir();
    if cfg!(windows) {
        let mut c = std::process::Command::new("explorer");
        if folder {
            c.arg(path);
        } else {
            c.arg(format!("/select,{}", path.display()));
        }
        return c.spawn().is_ok();
    }
    if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        if !folder {
            c.arg("-R");
        }
        return c.arg(path).spawn().is_ok();
    }
    if !file_manager_on_dbus() {
        return false;
    }
    let method = if folder { "ShowFolders" } else { "ShowItems" };
    std::process::Command::new("dbus-send")
        .args([
            "--session",
            "--type=method_call",
            "--dest=org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1",
            &format!("org.freedesktop.FileManager1.{method}"),
            &format!("array:string:{}", file_uri(path)),
            "string:",
        ])
        .spawn()
        .is_ok()
}

/// Open a file with the desktop's default application. False when there is no
/// opener to ask.
pub fn open_file(path: &Path) -> bool {
    let mut c = if cfg!(windows) {
        std::process::Command::new("explorer")
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else {
        std::process::Command::new("xdg-open")
    };
    c.arg(path).spawn().is_ok()
}

/// A FreeDesktop file manager runs or can be started on the session bus.
fn file_manager_on_dbus() -> bool {
    ["ListNames", "ListActivatableNames"].iter().any(|m| {
        std::process::Command::new("dbus-send")
            .args([
                "--session",
                "--print-reply",
                "--reply-timeout=1000",
                "--dest=org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                &format!("org.freedesktop.DBus.{m}"),
            ])
            .output()
            .is_ok_and(|o| {
                String::from_utf8_lossy(&o.stdout).contains("\"org.freedesktop.FileManager1\"")
            })
    })
}

/// `file://` URI with everything but unreserved characters and `/` escaped.
fn file_uri(path: &Path) -> String {
    let mut s = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_escape_commas_and_spaces() {
        assert_eq!(
            file_uri(Path::new("/home/a b/x,y.zip")),
            "file:///home/a%20b/x%2Cy.zip"
        );
    }

    #[test]
    fn serials_are_removed() {
        assert_eq!(
            anonymise_description("iiyama Corporation PL3493WQ 1256061200008"),
            "iiyama Corporation PL3493WQ"
        );
        assert_eq!(anonymise_description("BOE 0x0BCA"), "BOE 0x0BCA");
        let mut e = vec![0u8; 128];
        e[12..16].copy_from_slice(&[1, 2, 3, 4]);
        // Descriptor 2 = serial string, descriptor 3 = name.
        e[72..77].copy_from_slice(&[0, 0, 0, 0xFF, 0]);
        e[77..83].copy_from_slice(b"ABC123");
        e[90..95].copy_from_slice(&[0, 0, 0, 0xFC, 0]);
        e[95..99].copy_from_slice(b"NAME");
        let a = anonymise_edid(&e);
        assert_eq!(&a[12..16], &[0, 0, 0, 0]);
        assert!(a[77..90].iter().all(|&b| b == 0));
        assert_eq!(&a[95..99], b"NAME");
    }

    #[test]
    fn summary_numbers_are_short() {
        let v: Value = serde_json::json!({"hz": 99.98156068717608, "n": 597, "r": [55.0, 120.0], "z": -0.0001});
        assert_eq!(short(&v), "{hz 99.982, n 597, r [55, 120], z 0}");
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc(0), ("1970-01-01".into(), "00:00:00".into()));
        // 2026-12-03 19:30:05 UTC
        assert_eq!(utc(1_796_326_205), ("2026-12-03".into(), "19:30:05".into()));
        assert_eq!(utc(951_782_400).0, "2000-02-29");
    }
}
