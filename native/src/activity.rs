//! Which accounts are in use right now, from /proc only: open Claude Desktop
//! profiles, and Claude Code sessions (their environment names the org).

use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

fn procs() -> impl Iterator<Item = (String, Vec<String>)> {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let pid = e.file_name().into_string().ok()?;
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let mut argv: Vec<String> =
            raw.split(|&b| b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        if argv.len() == 1 {
            // Electron rewrites its cmdline as one space-joined string.
            argv = argv[0].split(' ').map(str::to_string).collect();
        }
        (!argv.is_empty()).then_some((pid, argv))
    })
}

fn open_profiles() -> HashSet<String> {
    procs()
        .filter(|(_, a)| a[0].ends_with("/claude-desktop") && !a.iter().any(|x| x.starts_with("--type=")))
        .map(|(_, a)| {
            a.iter()
                .find_map(|x| x.strip_prefix("--user-data-dir="))
                .map(|d| d.trim_end_matches('/').rsplit('/').next().unwrap_or(d).to_string())
                .unwrap_or_else(|| "Claude".into())
        })
        .collect()
}

fn code_sessions() -> HashMap<String, usize> {
    let mut sessions: HashMap<String, HashSet<String>> = HashMap::new();
    for (pid, argv) in procs() {
        if argv[0].rsplit('/').next() != Some("claude") {
            continue;
        }
        let Ok(env) = std::fs::read(format!("/proc/{pid}/environ")) else { continue };
        let mut org = None;
        let mut sid = None;
        for kv in env.split(|&b| b == 0) {
            let kv = String::from_utf8_lossy(kv);
            if let Some(v) = kv.strip_prefix("CLAUDE_CODE_ORGANIZATION_UUID=") {
                org = Some(v.to_string());
            } else if let Some(v) = kv.strip_prefix("CLAUDE_CODE_SESSION_ID=") {
                sid = Some(v.to_string());
            }
        }
        if let Some(org) = org {
            sessions.entry(org).or_default().insert(sid.unwrap_or(pid));
        }
    }
    sessions.into_iter().map(|(k, v)| (k, v.len())).collect()
}

/// {org: {"desktop": bool, "sessions": n}} for every account given or seen in use.
pub fn snapshot(profiles_by_org: &HashMap<String, Vec<String>>) -> Map<String, Value> {
    let running = open_profiles();
    let mut out: Map<String, Value> = profiles_by_org
        .iter()
        .map(|(org, p)| (org.clone(), json!({"desktop": p.iter().any(|x| running.contains(x)), "sessions": 0})))
        .collect();
    for (org, n) in code_sessions() {
        out.entry(org).or_insert_with(|| json!({"desktop": false, "sessions": 0}))["sessions"] = json!(n);
    }
    out
}
