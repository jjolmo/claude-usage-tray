//! Claude usage in the Linux system tray: session and weekly usage of the
//! account in use, the daily budget of the Claude Code usage guard, and the
//! cache the guard reads. Settings open the Python dialog on demand.

mod activity;
mod api;
mod cache;
mod config;
mod cookies;
mod icon;
mod view;

use ksni::blocking::TrayMethods;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

const USAGE_URL: &str = "https://claude.ai/settings/usage";

enum Msg {
    Refresh,
    Settings,
    SettingsClosed,
    Quit,
}

struct Tray {
    icon: Vec<ksni::Icon>,
    tip: String,
    lines: Vec<Option<String>>,
    updated: Option<String>,
    tx: Sender<Msg>,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "claude-usage-tray".into()
    }
    fn title(&self) -> String {
        "Claude Usage Tray".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "Claude usage".into(), description: self.tip.clone(), ..Default::default() }
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        let info = |label: String| StandardItem { label, enabled: false, ..Default::default() }.into();
        let action = |label: &str, f: fn(&mut Self)| {
            StandardItem { label: label.into(), activate: Box::new(f), ..Default::default() }.into()
        };
        let mut m: Vec<ksni::MenuItem<Self>> = self
            .lines
            .iter()
            .map(|l| match l {
                Some(t) => info(t.clone()),
                None => ksni::MenuItem::Separator,
            })
            .collect();
        m.push(ksni::MenuItem::Separator);
        if let Some(u) = &self.updated {
            m.push(info(format!("Updated {u}")));
            m.push(ksni::MenuItem::Separator);
        }
        m.push(action("Refresh Now", |t| {
            let _ = t.tx.send(Msg::Refresh);
        }));
        m.push(action("Open claude.ai usage", |_| open(USAGE_URL)));
        m.push(action("Settings...", |t| {
            let _ = t.tx.send(Msg::Settings);
        }));
        m.push(ksni::MenuItem::Separator);
        m.push(action("Quit", |t| {
            let _ = t.tx.send(Msg::Quit);
        }));
        m
    }
}

fn open(target: &str) {
    let _ = std::process::Command::new("xdg-open").arg(target).spawn();
}

/// Runs the Python settings dialog; tells the loop when it closes.
fn open_settings(tx: Sender<Msg>) {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let launcher = exe_dir.map(|d| d.join("claude-usage-tray-settings")).filter(|p| p.exists());
    let Some(launcher) = launcher else {
        open(&config::path().to_string_lossy());
        return;
    };
    std::thread::spawn(move || {
        let _ = std::process::Command::new(launcher).status();
        let _ = tx.send(Msg::SettingsClosed);
    });
}

struct State {
    cache: serde_json::Value,
    guard: Option<serde_json::Value>,
    updated: Option<String>,
}

fn present(handle: &ksni::blocking::Handle<Tray>, s: &State) -> bool {
    let errors = s.cache["errors"].as_object().filter(|e| !e.is_empty());
    let cached = view::cache_accounts(&s.cache);
    let (lines, accounts) = match &s.guard {
        Some(st) => (view::guard_lines(st), view::guard_accounts(st)),
        None => (view::cache_lines(&cached), cached),
    };
    let failed = accounts.is_empty() && errors.is_some();
    let (icon, lines) = if let Some(a) = view::most_active(&accounts) {
        let session = a.session.map(|p| format!("{p:.0}%")).unwrap_or("–".into());
        let weekly = a.weekly.map(|p| format!("{p:.0}%")).unwrap_or("–".into());
        (icon::icons(&session, Some(&weekly)), lines)
    } else if failed {
        let e = errors.unwrap().values().next().and_then(|v| v.as_str()).unwrap_or("?");
        (icon::icons("ERR", None), vec![Some(view::text_line(&format!("Error: {e}")))])
    } else {
        (icon::icons("...", None), vec![Some(view::text_line("Loading..."))])
    };
    let tip = lines.iter().map(|l| l.as_ref().map(|l| l.html.as_str()).unwrap_or("")).collect::<Vec<_>>().join("<br>");
    let plain = lines.into_iter().map(|l| l.map(|l| l.plain)).collect();
    let updated = s.updated.clone();
    handle.update(move |t| {
        t.icon = icon;
        t.tip = tip;
        t.lines = plain;
        t.updated = updated;
    });
    failed
}

fn main() {
    let (tx, rx) = channel();
    let handle = Tray { icon: icon::icons("...", None), tip: String::new(), lines: vec![], updated: None, tx: tx.clone() }
        .spawn()
        .expect("no StatusNotifierWatcher: is there a system tray?");

    let mut cfg = config::load();
    let mut refresher = cache::Refresher::new();
    let mut state = State { cache: cache::load(), guard: view::guard_status(), updated: None };
    present(&handle, &state);

    const MINUTE: Duration = Duration::from_secs(60);
    let mut next_poll = Instant::now();
    let mut next_tick = Instant::now() + MINUTE;
    loop {
        let now = Instant::now();
        if now >= next_poll {
            let (c, changed) = refresher.refresh_all(&mut cfg);
            if changed {
                config::save(&cfg);
            }
            state.cache = c;
            state.guard = view::guard_status();
            if view::cache_accounts(&state.cache).iter().any(|_| true) {
                state.updated = Some(chrono::Local::now().format("%H:%M").to_string());
            }
            let failed = present(&handle, &state);
            if !config::is_configured(&cfg) && !failed {
                let _ = tx.send(Msg::Settings);
            }
            // Retry sooner while every account fails.
            next_poll = Instant::now() + if failed { MINUTE } else { MINUTE * config::refresh_minutes(&cfg) as u32 };
            next_tick = Instant::now() + MINUTE;
        } else if now >= next_tick {
            // The budget moves with the clock too (a new day frees more), and so does activity.
            state.cache = cache::touch_activity();
            state.guard = view::guard_status();
            present(&handle, &state);
            next_tick = now + MINUTE;
        }
        let wait = next_poll.min(next_tick).saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(Msg::Refresh) => next_poll = Instant::now(),
            Ok(Msg::Settings) => open_settings(tx.clone()),
            Ok(Msg::SettingsClosed) => {
                cfg = config::load();
                next_poll = Instant::now();
            }
            Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    handle.shutdown().wait();
}
