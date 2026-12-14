//! What the tooltip and the menu say: the daily budget from the usage guard,
//! then one block per account. Each line comes as plain text (menu) and as
//! coloured markup (tooltip).

use chrono::{DateTime, Duration, Local, Utc};
use serde_json::Value;

pub struct Line {
    pub plain: String,
    pub html: String,
}

/// None is a blank line (a separator in the menu).
pub type Lines = Vec<Option<Line>>;

const CELLS: usize = 12;
const PARTIAL: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
const GREY: &str = "#7f8c8d";
const CREDIT: &str = "#27ae60";
pub const SESSION: &str = "#82d2ff";
pub const WEEKLY: &str = "#ffb450";

fn guard_script() -> std::path::PathBuf {
    crate::config::home().join(".claude/hooks/usage-guard.py")
}

/// The guard's `--status`, or None when the guard is not installed or fails.
pub fn guard_status() -> Option<Value> {
    let script = guard_script();
    if !script.exists() {
        return None;
    }
    let out = std::process::Command::new("python3").arg(script).arg("--status").output().ok()?;
    let st: Value = serde_json::from_slice(&out.stdout).ok()?;
    (st["ok"] == true).then_some(st)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace(' ', "&nbsp;")
}

/// Builds a line from (text, colour) runs; text without colour keeps the default.
fn line(runs: &[(String, Option<&str>)]) -> Line {
    // "plain\x00html": a cell whose tooltip glyph differs from the menu's.
    let split = |t: &str| t.split_once('\0').map(|(p, h)| (p.to_string(), h.to_string())).unwrap_or((t.into(), t.into()));
    let plain = runs.iter().map(|(t, _)| split(t).0).collect();
    let html = runs
        .iter()
        .map(|(t, c)| match c {
            Some(c) => format!("<font color=\"{c}\">{}</font>", esc(&split(t).1)),
            None => esc(&split(t).1),
        })
        .collect();
    Line { plain, html }
}

/// One cell `f` full (0..1): a block, an eighth, or the empty glyph.
fn cell(f: f64, empty: char) -> (char, bool) {
    let eighths = (f.clamp(0.0, 1.0) * 8.0).round() as usize;
    match eighths {
        8 => ('█', true),
        0 => (empty, false),
        n => (PARTIAL[n], true),
    }
}

/// Runs for cells covering [lo, hi) of a quantity, filled up to `spent`.
fn cells(n: usize, lo: f64, hi: f64, spent: f64, empty: char, empty_color: &'static str, fill: &'static str) -> Vec<(String, Option<&'static str>)> {
    let w = (hi - lo) / n as f64;
    (0..n)
        .map(|i| {
            let f = (spent - lo - i as f64 * w) / w;
            let (c, filled) = cell(f, empty);
            // The tooltip font leaves thin eighths looking like a gap: round them.
            let half = f >= 0.5;
            let html = if half { '█' } else { empty };
            (format!("{c}\0{html}"), Some(if half || (filled && c == '█') { fill } else { empty_color }))
        })
        .collect()
}

fn bar(pct: f64, fill: &'static str) -> Vec<(String, Option<&'static str>)> {
    cells(CELLS, 0.0, 100.0, pct, '░', GREY, fill)
}

fn fill_color(pct: f64) -> &'static str {
    if pct >= 100.0 {
        "#da4453"
    } else if pct >= 75.0 {
        "#f67400"
    } else {
        "#3daee9"
    }
}

fn parse(iso: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(iso).ok().map(|t| t.with_timezone(&Utc))
}

/// "Sat 01:00"; resets land at hh:59:59.9, so round to the hour they mean.
fn day_time(iso: &str) -> String {
    parse(iso).map(|t| (t + Duration::seconds(30)).with_timezone(&Local).format("%a %H:%M").to_string()).unwrap_or("?".into())
}

pub fn format_reset(iso: &str) -> String {
    let Some(t) = parse(iso) else { return "?".into() };
    let min = (t - Utc::now()).num_seconds() / 60;
    match min {
        m if m < 0 => "now".into(),
        m if m < 60 => format!("{m}m"),
        m if m < 24 * 60 => format!("{}h{}m", m / 60, m % 60),
        m => format!("{}d {}h", m / 1440, m / 60 % 24),
    }
}

/// Today's budget. When earlier days left part of their share unspent, the bar
/// starts with that leftover (green) before today's own share (grey), and the
/// percentage stays negative until the leftover is used up: 0% is where today's
/// share starts and 100% is where the guard stops for the day.
fn today(st: &Value) -> Line {
    let label = |t: String| (format!("  {t}"), None);
    if st["enabled"] == false {
        let mut r = bar(0.0, GREY);
        r.push(label("Today   guard off".into()));
        return line(&r);
    }
    if st["override"] == true {
        let mut r = bar(0.0, GREY);
        r.push(label("Today   limit skipped until tomorrow".into()));
        return line(&r);
    }
    if st["over"] == true {
        let resume = st["resume"].as_str().map(day_time).unwrap_or("weekly reset".into());
        let mut r = bar(100.0, fill_color(100.0));
        r.push(label(format!("Today   STOP · resume {resume}")));
        return line(&r);
    }
    let spent = st["today"].as_f64().unwrap_or(0.0);
    let total = spent + st["slack"].as_f64().unwrap_or(0.0).max(0.0);
    let daily = st["daily"].as_f64().unwrap_or(0.0);
    let credit = total - daily;
    if credit < 1.0 || daily <= 0.0 {
        let pct = if total > 0.0 { 100.0 * spent / total } else { 0.0 };
        let mut r = bar(pct, fill_color(pct));
        r.push(label(format!("Today   {pct:.0}% used")));
        return line(&r);
    }
    let pct = (spent - credit) / daily * 100.0;
    let fill = fill_color(pct);
    let n_credit = ((credit / total * CELLS as f64).round() as usize).clamp(1, CELLS - 1);
    let mut r = cells(n_credit, 0.0, credit, spent, '▒', CREDIT, fill);
    r.push(("│".into(), Some(GREY)));
    r.extend(cells(CELLS - n_credit, credit, total, spent, '░', GREY, fill));
    r.push(label(if pct < 0.0 {
        format!("Today   −{:.0}% · still on leftover", -pct)
    } else {
        format!("Today   {pct:.0}% used")
    }));
    line(&r)
}

pub struct Account {
    pub label: String,
    pub sessions: u64,
    pub desktop: bool,
    pub session: Option<f64>,
    pub session_reset: Option<String>,
    pub weekly: Option<f64>,
    pub reset: Option<String>,
}

fn active_of(a: &Value) -> (u64, bool) {
    (a["active"]["sessions"].as_u64().unwrap_or(0), a["active"]["desktop"] == true)
}

pub fn guard_accounts(st: &Value) -> Vec<Account> {
    st["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let (sessions, desktop) = active_of(a);
            Account {
                label: a["label"].as_str().unwrap_or("?").into(),
                sessions,
                desktop,
                session: a["session"].as_f64(),
                session_reset: a["session_reset"].as_str().map(Into::into),
                weekly: a["weekly"].as_f64(),
                reset: a["reset"].as_str().map(Into::into),
            }
        })
        .collect()
}

pub fn cache_accounts(cache: &Value) -> Vec<Account> {
    cache["accounts"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, a)| a["fetched_at"].is_string())
        .map(|(_, a)| {
            let (sessions, desktop) = active_of(a);
            Account {
                label: a["label"].as_str().unwrap_or("?").into(),
                sessions,
                desktop,
                session: a["session"]["pct"].as_f64(),
                session_reset: a["session"]["resets_at"].as_str().map(Into::into),
                weekly: a["weekly"]["pct"].as_f64(),
                reset: a["weekly"]["resets_at"].as_str().map(Into::into),
            }
        })
        .collect()
}

/// The account the icon shows: the one most in use now (the first on a tie).
pub fn most_active(accounts: &[Account]) -> Option<&Account> {
    accounts.iter().fold(None, |best: Option<&Account>, a| match best {
        Some(b) if (b.sessions, b.desktop) >= (a.sessions, a.desktop) => Some(b),
        _ => Some(a),
    })
}

fn account_lines(a: &Account, out: &mut Lines) {
    let mut parts = vec![];
    if a.sessions > 0 {
        parts.push(format!("{} session{}", a.sessions, if a.sessions == 1 { "" } else { "s" }));
    }
    if a.desktop {
        parts.push("Desktop".into());
    }
    let activity = if parts.is_empty() { String::new() } else { format!("   ● {}", parts.join(" · ")) };
    out.push(None);
    out.push(Some(line(&[(a.label.clone(), None), (activity, Some(CREDIT))])));
    if let Some(s) = a.session {
        let reset = a.session_reset.as_deref().map(|r| format!(" · {}", format_reset(r))).unwrap_or_default();
        let mut r = bar(s, SESSION);
        r.push((format!("  5h      {s:.0}%{reset}"), None));
        out.push(Some(line(&r)));
    }
    if let Some(w) = a.weekly {
        let reset = a.reset.as_deref().map(|r| format!(" · {}", day_time(r))).unwrap_or_default();
        let mut r = bar(w, WEEKLY);
        r.push((format!("  Week   {w:.0}%{reset}"), None));
        out.push(Some(line(&r)));
    }
}

pub fn guard_lines(st: &Value) -> Lines {
    let mut out = vec![Some(today(st))];
    for a in guard_accounts(st) {
        account_lines(&a, &mut out);
    }
    let labels: Vec<&str> = st["missing_labels"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
    for i in 0..st["missing"].as_u64().unwrap_or(0) as usize {
        let name = labels.get(i).copied().unwrap_or("Other account");
        out.push(None);
        out.push(Some(line(&[(format!("{name}: no data (log in on a Claude Desktop profile)"), None)])));
    }
    out
}

pub fn cache_lines(accounts: &[Account]) -> Lines {
    let mut out = vec![];
    for a in accounts {
        account_lines(a, &mut out);
    }
    if !out.is_empty() {
        out.remove(0);
    }
    out
}

pub fn text_line(s: &str) -> Line {
    line(&[(s.to_string(), None)])
}
