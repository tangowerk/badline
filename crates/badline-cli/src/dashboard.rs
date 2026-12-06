//! Test dashboard (#90): runs the headless suites (VICE testprogs against the
//! baseline, the frame-hash specs) and writes one self-contained HTML page with what
//! regressed, what got fixed, every result per suite and the trend over earlier
//! runs (`history.jsonl` next to it). `badline dashboard`, exit status 1 on
//! regressions.

use std::fmt::Write as _;

use serde_json::{Value, json};

/// How a test came out, judged against its expectation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    /// Fails although it is expected to pass.
    Regressed,
    /// Expected to fail (baseline) and now passes.
    Fixed,
    /// Expected to fail and still fails.
    Known,
    /// Has no reference yet (frame-hash shot without hash).
    New,
    Pass,
    /// Could not run here (file or ROM missing).
    Skipped,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Regressed => "regressed",
            Status::Fixed => "fixed",
            Status::Known => "known",
            Status::New => "new",
            Status::Pass => "pass",
            Status::Skipped => "skipped",
        }
    }

    /// Counts as a failing test (for the history and "since last run").
    pub fn failing(self) -> bool {
        matches!(self, Status::Regressed | Status::Known)
    }
}

/// One result row.
#[derive(Clone, Debug)]
pub struct Item {
    pub suite: String,
    pub id: String,
    pub status: Status,
    /// Why it failed, the baseline reason, or the hash.
    pub detail: String,
    /// Image beside the page (relative path), e.g. the screenshot diff.
    pub image: Option<String>,
    /// The last good picture (frame-hash shots that regressed), shown before `image`.
    pub before: Option<String>,
}

/// A whole run.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub items: Vec<Item>,
    /// Unix seconds at the start.
    pub time: u64,
    /// `git describe` of the working tree, if known.
    pub commit: String,
    pub seconds: f64,
}

impl Report {
    pub fn count(&self, s: Status) -> usize {
        self.items.iter().filter(|i| i.status == s).count()
    }

    fn key(i: &Item) -> String {
        format!("{}:{}", i.suite, i.id)
    }

    /// The history line of this run.
    pub fn history_line(&self) -> String {
        let fails: Vec<String> = self
            .items
            .iter()
            .filter(|i| i.status.failing())
            .map(Report::key)
            .collect();
        let ran: usize = self
            .items
            .iter()
            .filter(|i| i.status != Status::Skipped)
            .count();
        json!({
            "time": self.time,
            "commit": self.commit,
            "seconds": (self.seconds * 10.0).round() / 10.0,
            "ran": ran,
            "pass": self.count(Status::Pass) + self.count(Status::Fixed),
            "regressed": self.count(Status::Regressed),
            "known": self.count(Status::Known),
            "fails": fails,
        })
        .to_string()
    }
}

/// Earlier runs from `history.jsonl` (oldest first; bad lines are ignored).
pub fn parse_history(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.is_object())
        .collect()
}

/// Tests that fail now but passed in `last`, and that passed now but failed there
/// (only tests that ran in both).
pub fn since_last(r: &Report, last: Option<&Value>) -> (Vec<String>, Vec<String>) {
    let Some(last) = last else {
        return (Vec::new(), Vec::new());
    };
    let before: std::collections::BTreeSet<&str> = last["fails"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut worse = Vec::new();
    let mut better = Vec::new();
    for i in r.items.iter().filter(|i| i.status != Status::Skipped) {
        let k = Report::key(i);
        match (i.status.failing(), before.contains(k.as_str())) {
            (true, false) => worse.push(k),
            (false, true) => better.push(k),
            _ => {}
        }
    }
    (worse, better)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn date(unix: u64) -> String {
    // Civil date from days since 1970 (UTC), no time zone database needed.
    let (days, secs) = (unix / 86_400, unix % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!(
        "{y}-{m:02}-{d:02} {:02}:{:02} UTC",
        secs / 3600,
        secs / 60 % 60
    )
}

const CSS: &str = r#"
:root{--bg:#14112b;--panel:#211c4a;--line:#3a3375;--text:#e7e4ff;--muted:#9d97d1;
--pass:#5fd38d;--fail:#ff6b6b;--fixed:#6fb7ff;--known:#e0b44c;--new:#c792ea;--skip:#7d7aa0}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);
font:14px/1.45 system-ui,-apple-system,"Segoe UI",sans-serif}
main{max-width:1200px;margin:0 auto;padding:24px}
h1{font-size:22px;margin:0 0 4px}h2{font-size:16px;margin:28px 0 10px}
.sub{color:var(--muted)}
.tiles{display:flex;gap:12px;flex-wrap:wrap;margin:18px 0}
.tile{background:var(--panel);border:1px solid var(--line);border-radius:8px;padding:10px 16px;min-width:120px}
.tile b{display:block;font-size:24px}.tile span{color:var(--muted);font-size:12px}
.regressed{color:var(--fail)}.fixed{color:var(--fixed)}.known{color:var(--known)}
.pass{color:var(--pass)}.skipped{color:var(--skip)}.new{color:var(--new)}
.banner{padding:12px 16px;border-radius:8px;margin:12px 0;font-weight:600}
.banner.bad{background:#4a1a2a;border:1px solid var(--fail)}
.banner.good{background:#173a2a;border:1px solid var(--pass)}
.cards{display:grid;grid-template-columns:repeat(auto-fill,minmax(360px,1fr));gap:12px}
.card{background:var(--panel);border:1px solid var(--line);border-radius:8px;padding:10px}
.card img{width:100%;image-rendering:pixelated;border-radius:4px;margin-top:6px}
figure{margin:0}figcaption{color:var(--muted);font-size:12px}
.pair{display:grid;grid-template-columns:1fr 1fr;gap:8px}
.card .id{font-family:ui-monospace,monospace;word-break:break-all}
table{width:100%;border-collapse:collapse}td,th{padding:4px 8px;border-bottom:1px solid var(--line);text-align:left;vertical-align:top}
th{color:var(--muted);font-weight:500}td.id{font-family:ui-monospace,monospace;word-break:break-all}
td.detail{color:var(--muted)}a{color:var(--fixed)}
details{background:var(--panel);border:1px solid var(--line);border-radius:8px;margin:8px 0;padding:4px 12px}
summary{cursor:pointer;padding:6px 0;font-weight:600}
input{background:var(--bg);color:var(--text);border:1px solid var(--line);border-radius:6px;padding:6px 10px;width:320px}
.trend{background:var(--panel);border:1px solid var(--line);border-radius:8px;padding:12px}
.trend svg{width:100%;height:90px}
"#;

const JS: &str = r#"
const f=document.getElementById('filter');
f.addEventListener('input',()=>{const q=f.value.toLowerCase();
for(const r of document.querySelectorAll('tr[data-id]')){r.style.display=r.dataset.id.includes(q)?'':'none'}
for(const d of document.querySelectorAll('details')){if(q)d.open=true}});
"#;

/// Bars of failing tests per earlier run (and this one), regressions on top.
fn trend_svg(hist: &[Value], now: &Report) -> String {
    let mut runs: Vec<(u64, u64, String)> = hist
        .iter()
        .rev()
        .take(39)
        .rev()
        .map(|v| {
            (
                v["known"].as_u64().unwrap_or(0),
                v["regressed"].as_u64().unwrap_or(0),
                format!(
                    "{} {}",
                    date(v["time"].as_u64().unwrap_or(0)),
                    v["commit"].as_str().unwrap_or("")
                ),
            )
        })
        .collect();
    runs.push((
        now.count(Status::Known) as u64,
        now.count(Status::Regressed) as u64,
        "this run".into(),
    ));
    let max = runs.iter().map(|r| r.0 + r.1).max().unwrap_or(1).max(1) as f64;
    let w = 1000.0 / runs.len().max(10) as f64;
    let mut s = String::from(r#"<svg viewBox="0 0 1000 90" preserveAspectRatio="none">"#);
    for (i, (known, reg, label)) in runs.iter().enumerate() {
        let x = i as f64 * w + 2.0;
        let hk = *known as f64 / max * 80.0;
        let hr = *reg as f64 / max * 80.0;
        let _ = write!(
            s,
            r##"<g><title>{}: {known} known, {reg} regressed</title><rect x="{x:.1}" y="{:.1}" width="{:.1}" height="{hk:.1}" fill="#e0b44c"/><rect x="{x:.1}" y="{:.1}" width="{:.1}" height="{hr:.1}" fill="#ff6b6b"/></g>"##,
            esc(label),
            88.0 - hk,
            w - 4.0,
            88.0 - hk - hr,
            w - 4.0
        );
    }
    s.push_str("</svg>");
    s
}

fn card(i: &Item) -> String {
    let pic = |p: &String, cap: &str| {
        format!(
            r#"<figure><a href="{0}"><img src="{0}" alt=""></a><figcaption>{cap}</figcaption></figure>"#,
            esc(p)
        )
    };
    let img = match (&i.before, &i.image) {
        (Some(b), Some(n)) => format!(
            r#"<div class="pair">{}{}</div>"#,
            pic(b, "last good"),
            pic(n, "now")
        ),
        (_, Some(n)) => pic(n, ""),
        _ => String::new(),
    };
    format!(
        r#"<div class="card"><div><span class="{}">{}</span> · {}</div><div class="id">{}</div><div class="sub">{}</div>{img}</div>"#,
        i.status.label(),
        i.status.label().to_uppercase(),
        esc(&i.suite),
        esc(&i.id),
        esc(&i.detail)
    )
}

/// The page.
pub fn render_html(r: &Report, hist: &[Value]) -> String {
    let (worse, better) = since_last(r, hist.last());
    let mut h = String::new();
    let _ = write!(
        h,
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>badline test dashboard</title><style>{CSS}</style></head><body><main>"
    );
    let _ = write!(
        h,
        r#"<h1>badline test dashboard</h1><div class="sub">{} · {} · {:.0} s</div>"#,
        date(r.time),
        esc(if r.commit.is_empty() {
            "unknown commit"
        } else {
            &r.commit
        }),
        r.seconds
    );
    let reg = r.count(Status::Regressed);
    if reg > 0 {
        let _ = write!(
            h,
            r#"<div class="banner bad">{reg} regression{} – tests that are expected to pass fail.</div>"#,
            if reg == 1 { "" } else { "s" }
        );
    } else {
        let _ = write!(h, r#"<div class="banner good">No regressions.</div>"#);
    }
    h.push_str(r#"<div class="tiles">"#);
    for s in [
        Status::Pass,
        Status::Regressed,
        Status::Fixed,
        Status::Known,
        Status::New,
        Status::Skipped,
    ] {
        let n = r.count(s);
        if n > 0 || matches!(s, Status::Pass | Status::Regressed) {
            let _ = write!(
                h,
                r#"<div class="tile"><b class="{0}">{n}</b><span>{0}</span></div>"#,
                s.label()
            );
        }
    }
    h.push_str("</div>");
    if let Some(last) = hist.last() {
        let _ = write!(
            h,
            r#"<div class="sub">Since the last run ({}, {}): <span class="regressed">{} newly failing</span>, <span class="fixed">{} newly passing</span>.</div>"#,
            date(last["time"].as_u64().unwrap_or(0)),
            esc(last["commit"].as_str().unwrap_or("")),
            worse.len(),
            better.len()
        );
        if !worse.is_empty() {
            let _ = write!(
                h,
                r#"<div class="sub regressed">{}</div>"#,
                esc(&worse.join(", "))
            );
        }
    }
    let _ = write!(
        h,
        r#"<h2>Trend (failing tests per run)</h2><div class="trend">{}</div>"#,
        trend_svg(hist, r)
    );
    for (s, title) in [
        (Status::Regressed, "Regressions"),
        (Status::Fixed, "Now passing (remove from the baseline)"),
        (Status::New, "Without reference"),
    ] {
        let items: Vec<&Item> = r.items.iter().filter(|i| i.status == s).collect();
        if items.is_empty() {
            continue;
        }
        let _ = write!(
            h,
            r#"<h2 class="{}">{title}</h2><div class="cards">"#,
            s.label()
        );
        for i in items {
            h.push_str(&card(i));
        }
        h.push_str("</div>");
    }
    h.push_str(r#"<h2>All results</h2><input id="filter" placeholder="filter by id…">"#);
    let mut suites: Vec<&str> = r.items.iter().map(|i| i.suite.as_str()).collect();
    suites.dedup();
    for suite in suites {
        let mut items: Vec<&Item> = r.items.iter().filter(|i| i.suite == suite).collect();
        items.sort_by(|a, b| a.status.cmp(&b.status).then_with(|| a.id.cmp(&b.id)));
        let tally = |s| items.iter().filter(|i| i.status == s).count();
        let _ = write!(
            h,
            r#"<details{}><summary>{} – <span class="pass">{} pass</span>{}{}{}</summary><table><tr><th>status</th><th>test</th><th>detail</th></tr>"#,
            if tally(Status::Regressed) > 0 {
                " open"
            } else {
                ""
            },
            esc(suite),
            tally(Status::Pass) + tally(Status::Fixed),
            match tally(Status::Regressed) {
                0 => String::new(),
                n => format!(r#", <span class="regressed">{n} regressed</span>"#),
            },
            match tally(Status::Known) {
                0 => String::new(),
                n => format!(r#", <span class="known">{n} known</span>"#),
            },
            match tally(Status::Skipped) {
                0 => String::new(),
                n => format!(r#", <span class="skipped">{n} skipped</span>"#),
            },
        );
        for i in items {
            let detail = match &i.image {
                Some(p) => format!(r#"{} (<a href="{}">image</a>)"#, esc(&i.detail), esc(p)),
                None => esc(&i.detail),
            };
            let _ = write!(
                h,
                r#"<tr data-id="{}"><td class="{1}">{1}</td><td class="id">{2}</td><td class="detail">{detail}</td></tr>"#,
                esc(&i.id.to_lowercase()),
                i.status.label(),
                esc(&i.id)
            );
        }
        h.push_str("</table></details>");
    }
    let _ = write!(h, "</main><script>{JS}</script></body></html>");
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, status: Status) -> Item {
        Item {
            suite: "s".into(),
            id: id.into(),
            status,
            detail: "<x>".into(),
            image: None,
            before: None,
        }
    }

    #[test]
    fn since_last_and_history_round_trip() {
        let mut r = Report {
            items: vec![
                item("a", Status::Pass),
                item("b", Status::Regressed),
                item("c", Status::Known),
                item("d", Status::Skipped),
            ],
            time: 1_765_000_000,
            commit: "abc".into(),
            seconds: 1.0,
        };
        let hist = parse_history(&format!("garbage\n{}\n", r.history_line()));
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0]["regressed"], 1);
        // Next run: b passes, a fails, d still skipped (not counted).
        r.items[0].status = Status::Regressed;
        r.items[1].status = Status::Pass;
        let (worse, better) = since_last(&r, hist.last());
        assert_eq!(worse, vec!["s:a"]);
        assert_eq!(better, vec!["s:b"]);
        let page = render_html(&r, &hist);
        assert!(page.contains("1 regression –"));
        assert!(page.contains("&lt;x&gt;") && !page.contains("<x>"));
    }

    #[test]
    fn dates_are_civil_utc() {
        assert_eq!(date(0), "1970-01-01 00:00 UTC");
        assert_eq!(date(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(date(1_796_515_200 + 3_660), "2026-12-06 01:01 UTC");
    }
}
