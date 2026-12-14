//! What the panel, the tooltip and the icon show: how much of today's budget
//! is left, in days of quota (from the usage guard), and each account's week.

use chrono::{DateTime, Datelike, Duration, Local, Utc};
use serde_json::Value;

const DAYS: [&str; 7] = ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"];
pub const BLUE: u32 = 0x3daee9;
pub const BLUE_TEXT: u32 = 0x7cc8f0;
pub const GREEN: u32 = 0x27ae60;
pub const GREEN_TEXT: u32 = 0x4fc27f;
pub const GREY: u32 = 0x4d5359;
pub const TEXT: u32 = 0xeff0f1;
pub const RED: u32 = 0xda4453;
pub const RED_TEXT: u32 = 0xff6b7a;

pub struct Seg {
    pub grow: f32,
    pub color: u32,
    pub text: u32,
    pub label: &'static str,
    pub val: String,
}

pub struct Account {
    pub label: String,
    pub sessions: u64,
    pub desktop: bool,
    pub session: Option<f64>,
    pub weekly: Option<f64>,
    pub reset: Option<String>,
    pub charge: Option<String>,
}

impl Account {
    pub fn active(&self) -> bool {
        self.sessions > 0 || self.desktop
    }
    /// Days to the next charge as "-3d" (empty when unknown).
    pub fn charge_days(&self) -> String {
        let Some(t) = self.charge.as_deref().and_then(parse) else { return String::new() };
        let d = (t.with_timezone(&Local).date_naive() - Local::now().date_naive()).num_days().max(0);
        format!("-{d}d")
    }
    pub fn reset_day(&self) -> String {
        self.reset.as_deref().and_then(parse).map(|t| DAYS[local(t).weekday().num_days_from_monday() as usize].to_string()).unwrap_or_default()
    }
}

pub struct Summary {
    pub hero: String,
    pub hero_sub: String,
    pub hero_color: u32,
    pub segs: Vec<Seg>,
    pub accounts: Vec<Account>,
}

/// The guard's `--status`, or None when the guard is not installed or fails.
pub fn guard_status() -> Option<Value> {
    let script = crate::config::home().join(".claude/hooks/usage-guard.py");
    if !script.exists() {
        return None;
    }
    let out = std::process::Command::new("python3").arg(script).arg("--status").output().ok()?;
    let st: Value = serde_json::from_slice(&out.stdout).ok()?;
    (st["ok"] == true).then_some(st)
}

fn parse(iso: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(iso).ok().map(|t| t.with_timezone(&Utc))
}

/// Resets land at hh:59:59.9: round to the hour they mean.
fn local(t: DateTime<Utc>) -> DateTime<Local> {
    (t + Duration::seconds(30)).with_timezone(&Local)
}

/// "mañana 08:00", "hoy 18:00" or "sáb 01:00".
fn when(iso: &str) -> String {
    let Some(t) = parse(iso).map(local) else { return "?".into() };
    let today = Local::now().date_naive();
    let day = match (t.date_naive() - today).num_days() {
        0 => "hoy".to_string(),
        1 => "mañana".to_string(),
        _ => DAYS[t.weekday().num_days_from_monday() as usize].to_string(),
    };
    format!("{day} {}", t.format("%H:%M"))
}

/// One decimal with a comma, without a trailing ",0".
pub fn num(x: f64) -> String {
    let s = format!("{:.1}", x.max(0.0)).replace('.', ",");
    s.strip_suffix(",0").map(str::to_string).unwrap_or(s)
}

fn days(x: f64) -> String {
    let n = num(x);
    if n == "1" { "1 día".into() } else { format!("{n} días") }
}

fn seg(grow: f64, color: u32, text: u32, label: &'static str) -> Seg {
    Seg { grow: grow.max(0.0) as f32, color, text, label, val: num(grow) }
}

fn guard_accounts(st: &Value, cache: &Value) -> Vec<Account> {
    st["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| Account {
            label: a["label"].as_str().unwrap_or("?").into(),
            sessions: a["active"]["sessions"].as_u64().unwrap_or(0),
            desktop: a["active"]["desktop"] == true,
            session: a["session"].as_f64(),
            weekly: a["weekly"].as_f64(),
            reset: a["reset"].as_str().map(Into::into),
            charge: a["org"].as_str().and_then(|o| cache["accounts"][o]["billing"]["next_charge_at"].as_str()).map(Into::into),
        })
        .collect()
}

pub fn cache_accounts(cache: &Value) -> Vec<Account> {
    cache["accounts"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, a)| a["fetched_at"].is_string())
        .map(|(_, a)| Account {
            label: a["label"].as_str().unwrap_or("?").into(),
            sessions: a["active"]["sessions"].as_u64().unwrap_or(0),
            desktop: a["active"]["desktop"] == true,
            session: a["session"]["pct"].as_f64(),
            weekly: a["weekly"]["pct"].as_f64(),
            reset: a["weekly"]["resets_at"].as_str().map(Into::into),
            charge: a["billing"]["next_charge_at"].as_str().map(Into::into),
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

/// Today in days of quota. The guard's budget for today (spent + slack) can be
/// more than one day's share when usage that would expire unspent at a weekly
/// reset can be spent today: that part is the extra, spent before today's own day.
fn today(st: &Value) -> (String, String, u32, Vec<Seg>) {
    if st["enabled"] == false {
        return ("Sin límite".into(), "guard apagado".into(), TEXT, vec![]);
    }
    if st["override"] == true {
        return ("Sin límite".into(), "hasta mañana".into(), TEXT, vec![]);
    }
    if st["over"] == true {
        let until = st["resume"].as_str().map(when).unwrap_or("el reinicio semanal".into());
        return ("Parado".into(), format!("hasta {until}"), RED_TEXT, vec![seg(1.0, RED, RED_TEXT, "usado")]);
    }
    let daily = st["daily"].as_f64().filter(|d| *d > 0.0).unwrap_or(1.0);
    let spent = st["today"].as_f64().unwrap_or(0.0) / daily;
    let left = st["slack"].as_f64().unwrap_or(0.0).max(0.0) / daily;
    let extra = (spent + left - 1.0).max(0.0);
    if extra < 0.05 {
        let segs = vec![seg(spent, BLUE, BLUE_TEXT, "usado"), seg(left, GREY, TEXT, "quedan")];
        return (days(left), "para hoy".into(), TEXT, segs);
    }
    let extra_left = (extra - spent).max(0.0);
    let day_left = left - extra_left;
    let mut segs = vec![seg(spent, BLUE, BLUE_TEXT, "usado")];
    if extra_left > 0.0 {
        segs.push(seg(extra_left, GREEN, GREEN_TEXT, "extra"));
    }
    segs.push(seg(day_left, GREY, TEXT, "tu día"));
    (days(left), "para hoy".into(), if extra_left > 0.0 { GREEN_TEXT } else { TEXT }, segs)
}

pub fn summary(guard: Option<&Value>, cache: &Value) -> Summary {
    let (hero, hero_sub, hero_color, segs, accounts) = match guard {
        Some(st) => {
            let (h, s, c, segs) = today(st);
            (h, s, c, segs, guard_accounts(st, cache))
        }
        None => ("—".into(), "sin guard de uso".into(), TEXT, vec![], cache_accounts(cache)),
    };
    if accounts.is_empty() {
        if let Some(e) = cache["errors"].as_object().and_then(|e| e.values().next()).and_then(|v| v.as_str()) {
            return Summary { hero: "Error".into(), hero_sub: e.chars().take(40).collect(), hero_color: RED_TEXT, segs: vec![], accounts };
        }
    }
    Summary { hero, hero_sub, hero_color, segs, accounts }
}

fn font(color: u32, text: &str) -> String {
    format!("<font color=\"#{color:06x}\">{text}</font>")
}

/// The panel in miniature for the hover tooltip (Plasma renders simple markup).
/// (title, body): Plasma draws the title as the tooltip's heading.
pub fn tooltip(s: &Summary) -> (String, String) {
    let title = format!("{} {}", s.hero, s.hero_sub);
    let mut out = String::new();
    let total: f32 = s.segs.iter().map(|g| g.grow).sum();
    if total > 0.0 {
        const CELLS: usize = 18;
        let mut used = 0;
        let mut bar = String::new();
        for (i, g) in s.segs.iter().enumerate() {
            let n = if i + 1 == s.segs.len() { CELLS - used } else { ((g.grow / total) * CELLS as f32).round() as usize };
            let n = n.min(CELLS - used);
            used += n;
            bar += &font(g.color, &"█".repeat(n));
        }
        let legend: Vec<String> = s.segs.iter().map(|g| format!("{} {}", font(g.text, &format!("<b>{}</b>", g.val)), g.label)).collect();
        out += &format!("{bar}<br>{}", legend.join(" &nbsp;&nbsp;"));
    }
    if !s.accounts.is_empty() && !out.is_empty() {
        out += "<br>";
    }
    for a in &s.accounts {
        let dot = font(if a.active() { GREEN_TEXT } else { GREY }, "●");
        let w = a.weekly.map(|w| format!("{w:.0} %")).unwrap_or("–".into());
        out += &format!("<br>{dot} <b>{}</b> &nbsp;{w} {} &nbsp;{}", a.label, a.reset_day(), font(0xa1a9b1, &a.charge_days()));
    }
    let out = out.strip_prefix("<br>").unwrap_or(&out).to_string();
    (title, out)
}
