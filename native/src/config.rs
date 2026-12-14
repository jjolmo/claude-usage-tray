//! The tray config (~/.config/claude-usage-tray/config.json), shared with the
//! Python settings dialog. Unknown keys are kept as they are.

use serde_json::{json, Value};
use std::path::PathBuf;

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

pub fn xdg(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| home().join(default))
}

pub fn path() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("claude-usage-tray/config.json")
}

pub fn load() -> Value {
    let mut cfg = json!({"session_cookie": "", "org_id": "", "refresh_interval": 5, "accounts": {}});
    if let Some(Value::Object(stored)) =
        std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok())
    {
        for (k, v) in stored {
            cfg[k] = v;
        }
    }
    if !cfg["accounts"].is_object() {
        cfg["accounts"] = json!({});
    }
    cfg
}

pub fn save(cfg: &Value) {
    use std::os::unix::fs::PermissionsExt;
    let p = path();
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    if std::fs::write(&p, serde_json::to_string_pretty(cfg).unwrap()).is_ok() {
        // It holds session cookies.
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
}

pub fn is_configured(cfg: &Value) -> bool {
    cfg["session_cookie"].as_str().is_some_and(|s| !s.is_empty())
        || cfg["accounts"].as_object().is_some_and(|a| !a.is_empty())
}

pub fn refresh_minutes(cfg: &Value) -> u64 {
    cfg["refresh_interval"].as_u64().unwrap_or(5).clamp(1, 60)
}
