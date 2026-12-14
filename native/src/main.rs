//! Claude usage in the Linux system tray. The icon shows the session and weekly
//! usage of the account in use; a click opens a small panel with how much of
//! today's budget is left, in days of quota. It also writes the cache the
//! Claude Code usage guard reads. Settings open the Python dialog on demand.

mod activity;
mod api;
mod cache;
mod config;
mod cookies;
mod icon;
mod view;
mod wl;

slint::include_modules!();

use ksni::blocking::TrayMethods;
use slint::{Color, ModelRc, SharedString, VecModel};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

const USAGE_URL: &str = "https://claude.ai/settings/usage";
const PANEL_W: f32 = 280.0;

enum Msg {
    Refresh,
    Settings,
    SettingsClosed,
    Quit,
}

struct Tray {
    icon: Vec<ksni::Icon>,
    tip_title: String,
    tip: String,
    tx: Sender<Msg>,
    panel: bool,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "claude-usage-tray".into()
    }
    fn title(&self) -> String {
        "Uso de Claude".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: self.tip_title.clone(), description: self.tip.clone(), ..Default::default() }
    }
    fn activate(&mut self, x: i32, y: i32) {
        if self.panel {
            let _ = slint::invoke_from_event_loop(move || toggle(Some((x, y))));
        }
    }
    fn secondary_activate(&mut self, x: i32, y: i32) {
        self.activate(x, y);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        let item = |label: &str, f: fn(&mut Self)| StandardItem { label: label.into(), activate: Box::new(f), ..Default::default() }.into();
        vec![
            item("Actualizar", |t| {
                let _ = t.tx.send(Msg::Refresh);
            }),
            item("Abrir el uso en claude.ai", |_| open(USAGE_URL)),
            item("Ajustes…", |t| {
                let _ = t.tx.send(Msg::Settings);
            }),
            ksni::MenuItem::Separator,
            item("Salir", |t| {
                let _ = t.tx.send(Msg::Quit);
            }),
        ]
    }
}

fn toggle(pos: Option<(i32, i32)>) {
    if wl::is_visible() {
        wl::push(wl::Cmd::Hide);
    } else if !wl::just_hidden_by_focus() {
        wl::push(wl::Cmd::Show(pos));
    }
}

fn open(target: &str) {
    let _ = std::process::Command::new("xdg-open").arg(target).spawn();
}

/// Runs the Python settings dialog; tells the loop when it closes.
fn open_settings(tx: Sender<Msg>) {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let Some(launcher) = exe_dir.map(|d| d.join("claude-usage-tray-settings")).filter(|p| p.exists()) else {
        open(&config::path().to_string_lossy());
        return;
    };
    std::thread::spawn(move || {
        let _ = std::process::Command::new(launcher).status();
        let _ = tx.send(Msg::SettingsClosed);
    });
}

fn rgb(c: u32) -> Color {
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

thread_local! {
    static PANEL: std::cell::RefCell<Option<Panel>> = const { std::cell::RefCell::new(None) };
}

/// Hands the summary to the panel on the UI thread.
fn show_in_panel(s: &view::Summary) {
    let hero = SharedString::from(s.hero.as_str());
    let hero_sub = SharedString::from(s.hero_sub.as_str());
    let hero_color = s.hero_color;
    let segs: Vec<(f32, u32, u32, &'static str, String)> = s.segs.iter().map(|g| (g.grow, g.color, g.text, g.label, g.val.clone())).collect();
    let accs: Vec<(String, bool, f32, String, String, String)> = s
        .accounts
        .iter()
        .map(|a| {
            let w = a.weekly.unwrap_or(0.0);
            (a.label.clone(), a.active(), w as f32, a.weekly.map(|w| format!("{w:.0} %")).unwrap_or("–".into()), a.reset_day(), a.charge_days())
        })
        .collect();
    let _ = slint::invoke_from_event_loop(move || {
        PANEL.with(|p| {
            let Some(p) = &*p.borrow() else { return };
            p.set_hero(hero);
            p.set_hero_sub(hero_sub);
            p.set_hero_color(rgb(hero_color));
            let segs: Vec<Seg> = segs
                .into_iter()
                .map(|(grow, c, t, label, val)| Seg { grow, color: rgb(c), text: rgb(t), label: label.into(), val: val.into() })
                .collect();
            p.set_segs(ModelRc::new(VecModel::from(segs)));
            let accs: Vec<Acc> = accs
                .into_iter()
                .map(|(name, active, pct, pct_text, day, charge)| Acc {
                    name: name.into(),
                    active,
                    pct,
                    pct_text: pct_text.into(),
                    day: day.into(),
                    charge: charge.into(),
                })
                .collect();
            p.set_accounts(ModelRc::new(VecModel::from(accs)));
        });
    });
}

struct State {
    cache: serde_json::Value,
    guard: Option<serde_json::Value>,
}

/// Updates the icon, tooltip and panel; true when every account failed.
fn present(handle: &ksni::blocking::Handle<Tray>, s: &State, panel: bool) -> bool {
    let sum = view::summary(s.guard.as_ref(), &s.cache);
    let failed = sum.accounts.is_empty() && s.cache["errors"].as_object().is_some_and(|e| !e.is_empty());
    let icon = match view::most_active(&sum.accounts) {
        Some(a) => {
            let session = a.session.map(|p| format!("{p:.0}%")).unwrap_or("–".into());
            let weekly = a.weekly.map(|p| format!("{p:.0}%")).unwrap_or("–".into());
            icon::icons(&session, Some(&weekly))
        }
        None if failed => icon::icons("ERR", None),
        None => icon::icons("...", None),
    };
    let (tip_title, tip) = if failed {
        let e = s.cache["errors"].as_object().and_then(|e| e.values().next()).and_then(|v| v.as_str()).unwrap_or("?");
        ("Error".to_string(), e.to_string())
    } else {
        view::tooltip(&sum)
    };
    handle.update(move |t| {
        t.icon = icon;
        t.tip_title = tip_title;
        t.tip = tip;
    });
    if panel {
        show_in_panel(&sum);
    }
    failed
}

fn worker(rx: Receiver<Msg>, tx: Sender<Msg>, handle: ksni::blocking::Handle<Tray>, panel: bool) {
    let mut cfg = config::load();
    let mut refresher = cache::Refresher::new();
    let mut state = State { cache: cache::load(), guard: view::guard_status() };
    present(&handle, &state, panel);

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
            let failed = present(&handle, &state, panel);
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
            present(&handle, &state, panel);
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
            Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => std::process::exit(0),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn main() {
    let (tx, rx) = channel();
    let wl_app = wl::init();
    let has_panel = wl_app.is_some();
    let handle = Tray { icon: icon::icons("...", None), tip_title: "Uso de Claude".into(), tip: String::new(), tx: tx.clone(), panel: has_panel }
        .spawn()
        .expect("no StatusNotifierWatcher: is there a system tray?");

    let Some(app) = wl_app else {
        // No Wayland layer-shell: icon, tooltip and menu only.
        worker(rx, tx, handle, false);
        return;
    };
    let panel = Panel::new().expect("create the panel");
    let (t1, t2) = (tx.clone(), tx.clone());
    panel.on_refresh(move || {
        let _ = t1.send(Msg::Refresh);
    });
    panel.on_open_web(|| {
        wl::push(wl::Cmd::Hide);
        open(USAGE_URL);
    });
    panel.on_settings(move || {
        wl::push(wl::Cmd::Hide);
        let _ = t2.send(Msg::Settings);
    });
    let weak = panel.as_weak();
    PANEL.with(|p| *p.borrow_mut() = Some(panel));
    std::thread::spawn(move || worker(rx, tx, handle, true));
    if std::env::var_os("CLAUDE_USAGE_SHOW").is_some() {
        wl::push(wl::Cmd::Show(None));
    }
    app.run(PANEL_W, move || weak.upgrade().map_or(190.0, |p| p.get_content_height()));
}
