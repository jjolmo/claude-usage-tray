//! Local cache of every tracked account's usage in ~/.cache/claude-usage:
//! accounts.json (latest per account) and history.jsonl (14 days). The Claude
//! Code usage guard reads these files and never calls claude.ai itself.

use crate::{activity, api::Api, config, cookies};
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{json, Map, Value};
use sha2::Digest;
use std::collections::HashMap;
use std::path::PathBuf;

const HISTORY_DAYS: i64 = 14;

fn dir() -> PathBuf {
    config::xdg("XDG_CACHE_HOME", ".cache").join("claude-usage")
}

pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false)
}

pub fn load() -> Value {
    std::fs::read_to_string(dir().join("accounts.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({"accounts": {}}))
}

fn write_atomic(name: &str, text: &str) {
    let d = dir();
    let _ = std::fs::create_dir_all(&d);
    let tmp = d.join(format!(".{name}.tmp"));
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, d.join(name));
    }
}

fn append_history(entries: &[Value]) {
    let cutoff = (Utc::now() - Duration::days(HISTORY_DAYS)).to_rfc3339_opts(SecondsFormat::Micros, false);
    let old = std::fs::read_to_string(dir().join("history.jsonl")).unwrap_or_default();
    let mut lines: Vec<String> = old
        .lines()
        .filter(|l| {
            serde_json::from_str::<Value>(l).ok().and_then(|v| v["ts"].as_str().map(|t| t >= cutoff.as_str())) == Some(true)
        })
        .map(str::to_string)
        .collect();
    lines.extend(entries.iter().map(|e| e.to_string()));
    write_atomic("history.jsonl", &(lines.join("\n") + "\n"));
}

fn window(data: &Value, name: &str) -> Value {
    json!({"pct": data[name]["utilization"], "resets_at": data[name]["resets_at"]})
}

pub struct Refresher {
    api: Api,
    org_by_cookie: HashMap<[u8; 32], String>,
}

type Found = HashMap<String, Vec<(String, String)>>;

impl Refresher {
    pub fn new() -> Self {
        Refresher { api: Api::new(), org_by_cookie: HashMap::new() }
    }

    fn org_of(&mut self, cookie: &str) -> Result<String, String> {
        let id: [u8; 32] = sha2::Sha256::digest(cookie.as_bytes()).into();
        if let Some(org) = self.org_by_cookie.get(&id) {
            return Ok(org.clone());
        }
        let org = self.api.org_id(cookie).map_err(|e| e.to_string())?;
        self.org_by_cookie.insert(id, org.clone());
        Ok(org)
    }

    /// Every account with a usable cookie; new ones are added to the config.
    /// A source is a desktop profile name, "tray-config" or "manual".
    fn discover(&mut self, cfg: &mut Value, errors: &mut Map<String, Value>) -> (Found, bool) {
        let mut sources = cookies::session_keys();
        if let Some(c) = cfg["session_cookie"].as_str().filter(|c| !c.is_empty()) {
            sources.push(("tray-config".into(), c.into()));
        }
        for a in cfg["accounts"].as_object().unwrap().values() {
            if let Some(c) = a["cookie"].as_str().filter(|c| !c.is_empty()) {
                sources.push(("manual".into(), c.into()));
            }
        }
        let mut found: Found = HashMap::new();
        let mut changed = false;
        for (source, cookie) in sources {
            let org = match self.org_of(&cookie) {
                Ok(o) => o,
                Err(e) => {
                    errors.insert(source, json!(e));
                    continue;
                }
            };
            let accounts = cfg["accounts"].as_object_mut().unwrap();
            if !accounts.contains_key(&org) {
                let label = if source == "tray-config" || source == "manual" { org[..8].to_string() } else { source.clone() };
                accounts.insert(org.clone(), json!({"label": label, "track": true}));
                changed = true;
            }
            found.entry(org).or_default().push((source, cookie));
        }
        (found, changed)
    }

    /// Fetch every tracked account once and rewrite the cache.
    /// Returns (cache, config changed).
    pub fn refresh_all(&mut self, cfg: &mut Value) -> (Value, bool) {
        let mut errors = Map::new();
        let (found, changed) = self.discover(cfg, &mut errors);
        let previous = load()["accounts"].clone();
        let now = now_iso();
        let mut accounts = Map::new();
        let mut history = vec![];
        for (org, acc) in cfg["accounts"].as_object().unwrap() {
            if acc["track"].as_bool() == Some(false) {
                continue;
            }
            let sources = found.get(org).map(Vec::as_slice).unwrap_or(&[]);
            let profiles: Vec<&str> =
                sources.iter().map(|(s, _)| s.as_str()).filter(|s| *s != "tray-config" && *s != "manual").collect();
            let label = acc["label"].as_str().filter(|l| !l.is_empty()).map(str::to_string).unwrap_or(org[..8].into());
            let mut entry = json!({"label": label, "profiles": profiles});
            let mut data = None;
            let mut good_cookie = None;
            for (source, cookie) in sources {
                match self.api.usage(cookie, org) {
                    Ok(d) => {
                        data = Some(d);
                        good_cookie = Some(cookie);
                        break;
                    }
                    Err(e) => {
                        errors.insert(source.clone(), json!(e.to_string()));
                    }
                }
            }
            if let Some(d) = data {
                entry["fetched_at"] = json!(now);
                entry["weekly"] = window(&d, "seven_day");
                entry["session"] = window(&d, "five_hour");
                history.push(json!({"ts": now, "org": org, "weekly_pct": entry["weekly"]["pct"]}));
            } else if previous[org]["fetched_at"].is_string() {
                // Keep the last good reading; the guard decides whether it is too old.
                for k in ["fetched_at", "weekly", "session"] {
                    entry[k] = previous[org][k].clone();
                }
            }
            entry["billing"] = previous[org]["billing"].clone();
            if let Some(cookie) = good_cookie.filter(|_| billing_stale(&entry["billing"])) {
                if let Ok(d) = self.api.subscription(cookie, org) {
                    entry["billing"] = json!({
                        "fetched_at": now,
                        "next_charge_at": d["next_charge_at"],
                        "plan_ending_at": d["plan_ending_at"],
                        "status": d["status"],
                    });
                }
            }
            accounts.insert(org.clone(), entry);
        }
        let mut cache = json!({"updated_at": now, "errors": errors, "accounts": accounts});
        update_activity(&mut cache);
        write_atomic("accounts.json", &serde_json::to_string_pretty(&cache).unwrap());
        if !history.is_empty() {
            append_history(&history);
        }
        (cache, changed)
    }
}

/// The charge date changes rarely: ask again every 6 hours, or once it has passed.
fn billing_stale(b: &Value) -> bool {
    let at = |k: &str| b[k].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
    let now = chrono::Utc::now();
    match (at("fetched_at"), at("next_charge_at")) {
        (Some(f), Some(n)) => now - f.to_utc() > chrono::Duration::hours(6) || n.to_utc() <= now,
        (Some(f), None) => now - f.to_utc() > chrono::Duration::hours(6),
        _ => true,
    }
}

/// Mark which accounts are in use now (no network).
pub fn update_activity(cache: &mut Value) {
    let Some(accs) = cache["accounts"].as_object_mut() else { return };
    let profiles: HashMap<String, Vec<String>> = accs
        .iter()
        .map(|(org, a)| {
            let p = a["profiles"].as_array().map(|v| v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect());
            (org.clone(), p.unwrap_or_default())
        })
        .collect();
    let act = activity::snapshot(&profiles);
    for (org, a) in accs.iter_mut() {
        a["active"] = act.get(org).cloned().unwrap_or(json!({"desktop": false, "sessions": 0}));
    }
    cache["activity_at"] = json!(now_iso());
}

/// Refresh only the activity in the cache file, between network polls.
pub fn touch_activity() -> Value {
    let mut cache = load();
    update_activity(&mut cache);
    if dir().join("accounts.json").exists() {
        write_atomic("accounts.json", &serde_json::to_string_pretty(&cache).unwrap());
    }
    cache
}
