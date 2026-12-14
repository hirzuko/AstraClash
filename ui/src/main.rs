// SPDX-License-Identifier: GPL-3.0-only
#![windows_subsystem = "windows"]
mod configs;
use daemon::language::{russian, tr};
mod feedback;
mod platform;
mod startup;

use daemon::desktop::{self, Snapshot};
use slint::{ComponentHandle, Global, Model, ModelRc, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};
slint::slint! { #[edition = "1.19"] export { App, Ink, Row, Sample, Config, RuleItem, ProcessInfo } from "app.slint"; }

enum Task {
    Revise(String, Option<Vec<daemon::routing::Rule>>),
    Run(String, String, String),
    Add(String, String, String, i32, bool),
    Configure(String, i32, bool),
}
struct View {
    snap: Snapshot,
    preview: desktop::Preview,
    rules_scope: Option<(String, desktop::Preview)>,
    favorites: Option<desktop::Favorites>,
    queue: VecDeque<(usize, usize)>,
    total: usize,
    group: usize,
    delays: HashMap<(usize, usize), String>,
    traffic: Vec<(f32, f32)>,
    last: Instant,
}
fn delay_key(value: &str) -> u32 {
    value
        .split_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(u32::MAX)
}

#[test]
fn delay_sort_is_numeric() {
    assert!(delay_key(tr("9 ms", "9 мс")) < delay_key(tr("100 ms", "100 мс")));
    assert!(delay_key(tr("100 ms", "100 мс")) < delay_key(tr("Failed", "Сбой")));
    assert_eq!(delay_key(""), u32::MAX);
}
fn rows(previous: ModelRc<Row>, v: Vec<Row>) -> ModelRc<Row> {
    if let Some(model) = previous.as_any().downcast_ref::<VecModel<Row>>()
        && model.row_count() == v.len()
    {
        for (i, row) in v.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&row) {
                model.set_row_data(i, row);
            }
        }
        previous
    } else {
        ModelRc::new(VecModel::from(v))
    }
}
fn volume(n: u64) -> String {
    if n >= 1 << 30 {
        if russian() {
            format!("{:.2} ГБ", n as f64 / 1073741824.)
        } else {
            format!("{:.2} GB", n as f64 / 1073741824.)
        }
    } else {
        speed(n as f32).trim_end_matches(tr("/s", "/с")).to_string()
    }
}
fn speed(n: f32) -> String {
    if n >= 1048576. {
        if russian() {
            format!("{:.1} МБ/с", n / 1048576.)
        } else {
            format!("{:.1} MB/s", n / 1048576.)
        }
    } else if n >= 1024. {
        if russian() {
            format!("{:.1} КБ/с", n / 1024.)
        } else {
            format!("{:.1} KB/s", n / 1024.)
        }
    } else {
        if russian() {
            format!("{n:.0} Б/с")
        } else {
            format!("{n:.0} B/s")
        }
    }
}
fn update_status(ui: &App, s: &Snapshot) {
    ui.set_status(
        if s.starting {
            tr("Starting", "Запускается")
        } else if !s.ready {
            tr("Core stopped", "Ядро остановлено")
        } else if s.proxy == "on" {
            tr("Proxy is on", "Прокси включён")
        } else {
            tr("Core running", "Ядро работает")
        }
        .into(),
    );
    ui.set_mode(
        match s.mode.as_str() {
            "rule" => tr("Rules", "Правила"),
            "global" => tr("Global", "Глобальный"),
            "direct" => tr("Direct", "Напрямую"),
            _ => "—",
        }
        .into(),
    );
}
impl View {
    fn refresh(&self, ui: &App) {
        let s = &self.snap;
        ui.set_group(self.group as i32 + 1);
        ui.set_groups(rows(
            ui.get_groups(),
            s.groups
                .iter()
                .enumerate()
                .map(|(i, g)| Row {
                    title: g.name.as_str().into(),
                    picked: i == self.group,
                    id: i as i32 + 1,
                    ..Default::default()
                })
                .collect(),
        ));
        let mut nodes = vec![];
        let filter = ui.get_filter().to_lowercase();
        let group = s.groups.get(self.group);
        ui.set_current_group(
            group
                .map(|g| g.name.as_str())
                .unwrap_or(tr("Servers", "Серверы"))
                .into(),
        );
        ui.set_selectable(group.is_some_and(|g| g.selectable));
        let names = group.map(|g| &g.nodes).unwrap_or(&self.preview.nodes);
        for (i, n) in names.iter().enumerate() {
            let favorite = self
                .favorites
                .as_ref()
                .is_some_and(|f| f.contains(&(s.active.clone(), n.clone())));
            if ui.get_favorites_only() && !favorite {
                continue;
            }
            let protocol = self
                .preview
                .protocols
                .get(n)
                .map(String::as_str)
                .unwrap_or_else(|| {
                    if s.groups.iter().any(|g| g.name == *n) {
                        tr("Group", "Группа")
                    } else {
                        tr("Built-in", "Встроенный")
                    }
                });
            if !n.to_lowercase().contains(&filter) && !protocol.to_lowercase().contains(&filter) {
                continue;
            }
            nodes.push(Row {
                title: n.as_str().into(),
                picked: group.is_some_and(|g| g.current == *n),
                protocol: protocol.into(),
                favorite,
                id: i as i32 + 1,
                delay: self
                    .delays
                    .get(&(self.group, i))
                    .map(String::as_str)
                    .unwrap_or("")
                    .into(),
            });
        }
        if ui.get_sorted() {
            nodes.sort_by_key(|row| delay_key(&row.delay));
        }
        ui.set_nodes(rows(ui.get_nodes(), nodes));
    }
    fn update(&mut self, ui: &App, s: Snapshot) {
        if ui.get_page() == 5 && !ui.get_paused() {
            let filter = ui.get_app_filter().to_lowercase();
            ui.set_apps(ModelRc::new(VecModel::from(
                s.processes
                    .iter()
                    .filter(|p| p.name.to_lowercase().contains(&filter))
                    .map(|p| ProcessInfo {
                        title: if p.name == "Без имени" {
                            tr("Unnamed", "Без имени")
                        } else {
                            p.name.as_str()
                        }
                        .into(),
                        count: p.count as i32,
                        up: volume(p.up).into(),
                        down: volume(p.down).into(),
                    })
                    .collect::<Vec<_>>(),
            )));
            ui.set_events(ModelRc::new(VecModel::from(
                s.events
                    .iter()
                    .map(|line| daemon::language::event(line).into())
                    .collect::<Vec<_>>(),
            )));
        }
        let dt = self.last.elapsed().as_secs_f32().max(0.01);
        self.last = Instant::now();
        let same = self.snap.ready && s.ready && s.active == self.snap.active;
        let rate = |a: u64, b: u64| {
            if same {
                a.saturating_sub(b) as f32 / dt
            } else {
                0.
            }
        };
        let (down, up) = (rate(s.down, self.snap.down), rate(s.up, self.snap.up));
        if !same {
            self.traffic.fill((0., 0.));
        }
        if s.ready || self.snap.ready {
            self.traffic.rotate_left(1);
            self.traffic[59] = (down, up);
            let peak = self
                .traffic
                .iter()
                .fold(1024f32, |p, (d, u)| p.max(*d).max(*u));
            ui.set_history(ModelRc::new(VecModel::from(
                self.traffic
                    .iter()
                    .map(|(d, u)| Sample {
                        down: d / peak,
                        up: u / peak,
                    })
                    .collect::<Vec<_>>(),
            )));
        }
        ui.set_down(speed(down).into());
        ui.set_up(speed(up).into());
        ui.set_online(true);
        ui.set_ready(s.ready);
        ui.set_service(s.service);
        ui.set_installed(s.installed);
        ui.set_tun(s.tun);
        ui.set_boot_tun(s.boot);
        if s.tun {
            ui.set_prefer_tun(true);
        }
        if !s.installed {
            ui.set_prefer_tun(false);
        }
        ui.set_proxy(s.proxy == "on");
        ui.set_other(s.proxy == "other");
        update_status(ui, &s);
        if ui.get_active().as_str() != s.active {
            ui.set_edit_index(-1);
            ui.set_active(s.active.as_str().into());
        }
        let default_group = s
            .groups
            .iter()
            .position(|g| {
                if s.mode == "global" {
                    g.name == "GLOBAL"
                } else {
                    g.name != "GLOBAL" && g.selectable
                }
            })
            .unwrap_or(0);
        let mut node = s
            .groups
            .get(default_group)
            .map(|g| g.current.as_str())
            .unwrap_or("—");
        for _ in 0..8 {
            if let Some(next) = s.groups.iter().find(|g| g.name == node) {
                node = &next.current;
            } else {
                break;
            }
        }
        ui.set_node(if s.mode == "direct" { "DIRECT" } else { node }.into());
        let revised = self.snap.revision != s.revision;
        let configs_changed =
            revised || self.snap.active != s.active || self.snap.profiles != s.profiles;
        if revised && self.snap.active == s.active {
            self.preview = desktop::preview(&s.active).unwrap_or_default();
        }
        let changed = self.snap.groups != s.groups || configs_changed;
        if self.snap.active != s.active {
            self.preview = desktop::preview(&s.active).unwrap_or_default();
            ui.set_filter("".into());
            ui.set_favorites_only(false);
        }
        let layout_changed = s.groups.len() != self.snap.groups.len()
            || s.groups
                .iter()
                .zip(&self.snap.groups)
                .any(|(a, b)| a.name != b.name || a.nodes != b.nodes);
        if !same || layout_changed || s.mode != self.snap.mode || self.group >= s.groups.len() {
            self.group = default_group;
            self.delays.clear();
            self.queue.clear();
            ui.set_scanning(false);
        }
        let refresh = changed || s.mode != self.snap.mode;
        self.snap = s;
        if configs_changed {
            if let Some((name, data)) = &mut self.rules_scope {
                if !self.snap.profiles.contains(name) {
                    self.rules_scope = None;
                    ui.set_edit_index(-1);
                } else if revised && let Ok(fresh) = desktop::preview(name) {
                    *data = fresh;
                }
            }
            self.configs(ui);
        }
        if refresh {
            self.refresh(ui);
        }
    }
}

async fn run_command(op: &str, a: &str, b: &str) -> anyhow::Result<String> {
    if op == "service" {
        return startup::setup_service(a);
    }
    if op != "connect" {
        return desktop::command(op, a, b).await;
    }
    platform::connect_proxy().await
}

fn main() -> anyhow::Result<()> {
    if !platform::unique("AstraClash.Window") {
        platform::focus();
        return Ok(());
    }
    platform::spawn("astraclash-tray.exe", &[])?;
    use slint::winit_030::{
        WinitWindowAccessor,
        winit::{
            platform::windows::{IconExtWindows, WindowAttributesExtWindows},
            window::Icon,
        },
    };
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(|attrs| {
            let icon = Icon::from_resource(101, None).ok();
            attrs.with_window_icon(icon.clone()).with_taskbar_icon(icon)
        })
        .select()?;
    let ui = App::new()?;
    daemon::language::load();
    Ink::get(&ui).set_russian(russian());
    let window = ui.as_weak();
    ui.on_window_action(move |op| {
        let Some(app) = window.upgrade() else { return };
        match op.as_str() {
            "close" => {
                let _ = app.hide();
            }
            "move" => {
                let _ = app
                    .window()
                    .with_winit_window(|native| native.drag_window());
            }
            _ => {}
        }
    });
    let weak = ui.as_weak();
    ui.on_login(move |mode| {
        let Some(window) = weak.upgrade() else { return };
        if window.get_saving_login() {
            return;
        }
        window.set_saving_login(true);
        let target = weak.clone();
        std::thread::spawn(move || {
            let result = startup::change(mode);
            let _ = target.upgrade_in_event_loop(move |app| {
                app.set_saving_login(false);
                match result {
                    Ok(value) => {
                        app.set_login_mode(value.parse().unwrap_or(-1));
                        app.set_login_note("".into());
                    }
                    Err(_) => app.set_login_note(
                        tr(
                            "Could not access Windows Task Scheduler",
                            "Не удалось получить доступ к планировщику Windows",
                        )
                        .into(),
                    ),
                }
            });
        });
    });
    let theme = daemon::data_root()?.join("theme");
    let _ = std::fs::create_dir_all(theme.parent().unwrap());
    let style = theme.with_file_name("style");
    let settings = std::fs::read_to_string(&style).unwrap_or_default();
    Ink::get(&ui).set_quick(settings.contains("quick"));
    Ink::get(&ui).set_compact(settings.contains("compact"));
    let weak = ui.as_weak();
    ui.on_style(move |quick, compact| {
        if let Some(window) = weak.upgrade() {
            Ink::get(&window).set_quick(quick);
            Ink::get(&window).set_compact(compact);
            let _ = std::fs::write(
                &style,
                format!(
                    "{} {}",
                    if quick { "quick" } else { "smooth" },
                    if compact { "compact" } else { "normal" }
                ),
            );
        }
    });
    let preference = std::fs::read_to_string(&theme).unwrap_or_default();
    let method = theme.with_file_name("connection");
    ui.set_prefer_tun(std::fs::read_to_string(&method).is_ok_and(|s| s == "tun"));
    let weak = ui.as_weak();
    ui.on_method(move |tun| {
        if let Some(window) = weak.upgrade() {
            if let Some(dir) = method.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::write(&method, if tun { "tun" } else { "proxy" }).is_ok() {
                window.set_prefer_tun(tun);
            }
        }
    });
    let effects = theme.with_file_name("feedback");
    let saved = std::fs::read_to_string(&effects).unwrap_or_default();
    Ink::get(&ui).set_motion(!saved.contains("static"));
    Ink::get(&ui).set_sounds(!saved.contains("silent"));
    Ink::get(&ui).on_cue(feedback::play);
    let weak = ui.as_weak();
    ui.on_effects(move |motion, sounds| {
        if let Some(ui) = weak.upgrade() {
            let ink = Ink::get(&ui);
            if sounds && !ink.get_sounds() {
                feedback::play(1);
            }
            ink.set_motion(motion);
            ink.set_sounds(sounds);
            let _ = std::fs::write(
                &effects,
                format!(
                    "{} {}",
                    if motion { "motion" } else { "static" },
                    if sounds { "audio" } else { "silent" }
                ),
            );
        }
    });
    let apply_theme = |ui: &App, index: i32| {
        ui.set_theme_index(index);
        Ink::get(ui).set_dark(if index == 0 {
            desktop::dark_preference()
        } else {
            index == 2
        });
    };
    apply_theme(
        &ui,
        match preference.trim() {
            "light" => 1,
            "dark" => 2,
            _ => 0,
        },
    );
    let weak = ui.as_weak();
    ui.on_theme(move |index| {
        if let Some(ui) = weak.upgrade() {
            apply_theme(&ui, index);
            let _ = std::fs::create_dir_all(theme.parent().unwrap());
            let _ = std::fs::write(
                &theme,
                match index {
                    1 => "light",
                    2 => "dark",
                    _ => "system",
                },
            );
        }
    });
    let view = Rc::new(RefCell::new(View {
        snap: Default::default(),
        preview: Default::default(),
        rules_scope: None,
        favorites: desktop::favorites().ok(),
        queue: VecDeque::new(),
        total: 0,
        group: 0,
        delays: HashMap::new(),
        traffic: vec![(0., 0.); 60],
        last: Instant::now(),
    }));
    let lang_view = view.clone();
    let lang_ui = ui.as_weak();
    ui.on_language(move |ru| {
        let Some(ui) = lang_ui.upgrade() else { return };
        if ru == russian() {
            return;
        }
        if daemon::language::save(ru).is_err() {
            ui.set_failure(true);
            ui.set_note(tr("Could not save language", "Не удалось сохранить язык").into());
            return;
        }
        Ink::get(&ui).set_russian(ru);
        ui.set_note("".into());
        ui.set_login_note("".into());
        ui.set_failure(false);
        let mut v = lang_view.borrow_mut();
        update_status(&ui, &v.snap);
        if let Ok(preview) = desktop::preview(&v.snap.active) {
            v.preview = preview;
        }
        if let Some((name, data)) = &mut v.rules_scope
            && let Ok(fresh) = desktop::preview(name)
        {
            *data = fresh;
        }
        for delay in v.delays.values_mut() {
            let n = delay_key(delay);
            *delay = if n == u32::MAX {
                tr("Failed", "Сбой").into()
            } else {
                format!("{} {}", n, tr("ms", "мс"))
            };
        }
        v.configs(&ui);
        v.refresh(&ui);
    });
    let (tx, rx) = mpsc::channel::<Task>();
    let (out, events) = mpsc::channel();
    let wake = ui.as_weak();
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let monitor = Arc::new(AtomicBool::new(false));
    let monitoring = monitor.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut pending = None;
        loop {
            let result = pending.take().map(|task| match task {
                Task::Revise(name, rules) => {
                    let op = if rules.is_some() { "rules" } else { "refresh" };
                    let result = rt
                        .block_on(desktop::revise(&name, rules))
                        .map(|_| String::new());
                    (op.to_owned(), name, String::new(), result)
                }
                Task::Run(op, a, b) => {
                    let r = rt.block_on(run_command(&op, &a, &b));
                    (op, a, b, r)
                }
                Task::Configure(name, index, hwid) => (
                    "configure".into(),
                    name.clone(),
                    String::new(),
                    desktop::configure(&name, index, hwid).map(|_| String::new()),
                ),
                Task::Add(name, ua, url, index, hwid) => (
                    "add".to_string(),
                    String::new(),
                    String::new(),
                    rt.block_on(desktop::add(&name, ua, url, index, hwid))
                        .map(|_| name),
                ),
            });
            let mut snapshot = rt.block_on(desktop::poll_view(monitoring.load(Ordering::Relaxed)));
            if snapshot.is_err() {
                std::thread::sleep(Duration::from_millis(220));
                snapshot = rt.block_on(desktop::poll_view(monitoring.load(Ordering::Relaxed)));
            }
            let wait = if snapshot.as_ref().is_ok_and(|s| s.starting) {
                200
            } else {
                1000
            };
            if out.send((snapshot, result)).is_err() {
                break;
            }
            if wake
                .upgrade_in_event_loop(|window| window.invoke_drain())
                .is_err()
            {
                break;
            }
            match rx.recv_timeout(Duration::from_millis(wait)) {
                Ok(task) => pending = Some(task),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                _ => {}
            }
        }
    });
    let weak = ui.as_weak();
    let v = view.clone();
    let send = tx.clone();
    let batch_tx = tx.clone();
    let rule_tx = tx.clone();
    let rule_view = view.clone();
    let rule_ui = ui.as_weak();
    let expiry = Rc::new(RefCell::new(Instant::now()));
    let rule_expiry = expiry.clone();
    let scoped = view.clone();
    let scope_ui = ui.as_weak();
    ui.on_open_rules(move |name| {
        if let Some(ui) = scope_ui.upgrade()
            && !ui.get_busy()
            && scoped.borrow_mut().open_rules(&ui, &name).is_err()
        {
            ui.set_note(
                tr(
                    "Could not open profile rules",
                    "Не удалось открыть правила профиля",
                )
                .into(),
            );
            ui.set_failure(true);
        }
    });
    ui.on_rule_action(move |op, id| {
        let Some(ui) = rule_ui.upgrade() else { return };
        if ui.get_busy() && op != "filter" {
            return;
        }
        let Ok(current) = rule_view.try_borrow() else {
            return;
        };
        match current.edit(&ui, &op, id) {
            Ok(Some(rules)) => {
                ui.set_busy(true);
                let _ = rule_tx.send(Task::Revise(current.rules_name().to_owned(), Some(rules)));
            }
            Err(_) => {
                ui.set_failure(true);
                ui.set_note(
                    tr(
                        "Check the rule value and destination",
                        "Проверьте значение и направление правила",
                    )
                    .into(),
                );
                *rule_expiry.borrow_mut() = Instant::now() + Duration::from_secs(5);
            }
            _ => {}
        }
    });
    let action_expiry = expiry.clone();
    ui.on_act(move |op, a, b| {
        let Some(ui) = weak.upgrade() else { return };
        if op == "favorite" || op == "sort" || op == "favorites" || op == "batch" {
            let mut view = v.borrow_mut();
            match op.as_str() {
                "favorite" => {
                    let key = (view.snap.active.clone(), a.to_string());
                    let saved = view.favorites.as_mut().is_some_and(|items| {
                        let mut updated = items.clone();
                        if !updated.remove(&key) {
                            updated.insert(key);
                        }
                        if desktop::save_favorites(&updated).is_err() {
                            return false;
                        }
                        *items = updated;
                        true
                    });
                    if !saved {
                        ui.set_note(
                            tr("Could not save favorites", "Не удалось сохранить избранное").into(),
                        );
                        ui.set_failure(true);
                        *action_expiry.borrow_mut() = Instant::now() + Duration::from_secs(5);
                    }
                }
                "sort" => ui.set_sorted(!ui.get_sorted()),
                "favorites" => ui.set_favorites_only(!ui.get_favorites_only()),
                _ => {
                    view.queue.clear();
                    if !ui.get_scanning() {
                        let group = view.group;
                        view.queue = ui
                            .get_nodes()
                            .iter()
                            .map(|n| (group, n.id as usize - 1))
                            .collect();
                        view.total = view.queue.len();
                    }
                    ui.set_scanning(!view.queue.is_empty());
                }
            }
            view.refresh(&ui);
            return;
        }
        v.borrow_mut().queue.clear();
        ui.set_scanning(false);
        if op == "use" && a == ui.get_active() {
            ui.set_page(1);
            ui.set_filter("".into());
            ui.set_favorites_only(false);
            v.borrow().refresh(&ui);
            return;
        }
        if op == "refresh" {
            ui.set_busy(true);
            let _ = send.send(Task::Revise(a.to_string(), None));
            return;
        }
        if op == "group" {
            let mut view = v.borrow_mut();
            view.group = a.parse::<usize>().unwrap_or(1).saturating_sub(1);
            view.refresh(&ui);
            return;
        }
        ui.set_busy(true);
        if op == "ping"
            && let Some(row) = ui
                .get_nodes()
                .iter()
                .find(|row| row.id.to_string() == b.as_str())
        {
            ui.set_pending(row.title);
        }
        let _ = send.send(Task::Run(op.to_string(), a.to_string(), b.to_string()));
    });
    let weak = ui.as_weak();
    ui.on_paste(move || {
        if let Some(ui) = weak.upgrade() {
            if let Some(text) = arboard::Clipboard::new()
                .ok()
                .and_then(|mut c| c.get_text().ok())
                .filter(|t| !t.trim().is_empty() && t.len() <= 4 * 1024 * 1024)
            {
                ui.set_address(text.split_whitespace().collect::<Vec<_>>().join(" ").into());
            } else {
                ui.set_address("".into());
                ui.set_note(
                    tr(
                        "Clipboard empty or text too long",
                        "Буфер пуст или текст слишком большой",
                    )
                    .into(),
                );
            }
        }
    });
    let weak = ui.as_weak();
    let configure = tx.clone();
    ui.on_configure(move |name, index, hwid| {
        if let Some(ui) = weak.upgrade() {
            if ui.get_busy() {
                return;
            }
            ui.set_busy(true);
            let _ = configure.send(Task::Configure(name.to_string(), index, hwid));
        }
    });
    let weak = ui.as_weak();
    ui.on_import_profile(move |name, agent, url, index, hwid| {
        if let Some(ui) = weak.upgrade() {
            ui.set_busy(true);
        }
        let _ = tx.send(Task::Add(
            name.trim().into(),
            agent.trim().into(),
            url.trim().into(),
            index,
            hwid,
        ));
    });
    let weak = ui.as_weak();
    // Auto-reset event belongs to this window instance and disappears on exit.
    let quit = unsafe {
        windows_sys::Win32::System::Threading::CreateEventW(
            std::ptr::null(),
            0,
            0,
            platform::wide("Local\\AstraClash.QuitUI").as_ptr(),
        )
    };
    let filter = RefCell::new(String::new());
    ui.on_drain(move || {
        if !quit.is_null()
            && unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(quit, 0) } == 0
        {
            let _ = slint::quit_event_loop();
            return;
        }
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_page() == 2 {
            ui.set_now_minutes(
                (std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
                    / 60) as i32,
            );
        }
        monitor.store(ui.get_page() == 5 && !ui.get_paused(), Ordering::Relaxed);
        let Ok(mut view) = view.try_borrow_mut() else {
            return;
        };
        if filter.borrow().as_str() != ui.get_filter().as_str() {
            *filter.borrow_mut() = ui.get_filter().to_string();
            view.refresh(&ui);
        }
        if *expiry.borrow() < Instant::now() && !ui.get_note().is_empty() {
            ui.set_note("".into());
            ui.set_failure(false);
        }
        for (s, result) in events.try_iter() {
            match s {
                Ok(snapshot) => view.update(&ui, snapshot),
                Err(_) => {
                    view.queue.clear();
                    ui.set_scanning(false);
                    ui.set_online(false);
                    ui.set_ready(false);
                    ui.set_status(tr("Offline","Нет связи").into());
                }
            }
            if let Some((op, a, b, r)) = result {
                ui.set_busy(false);
                ui.set_pending("".into());
                ui.set_failure(r.is_err());
                if Ink::get(&ui).get_sounds() && op != "ping" {
                    feedback::play(if r.is_err() {
                        3
                    } else if op == "proxy" || op == "stop" {
                        2
                    } else {
                        1
                    });
                }
                if r.is_ok() && matches!(op.as_str(), "rules" | "refresh" | "configure") {
                    view.preview = desktop::preview(&view.snap.active).unwrap_or_default();
                    if let Some((name, data)) = &mut view.rules_scope
                        && let Ok(fresh) = desktop::preview(name)
                    {
                        *data = fresh;
                    }
                    ui.set_edit_index(-1);
                    view.configs(&ui);
                    view.refresh(&ui);
                }
                let message = match op.as_str() {
                    "ping" => {
                        let delay = r
                            .as_ref()
                            .ok()
                            .and_then(|s| s.rsplit_once(": "))
                            .map(|(_, n)| n.replace(" ms", tr(" ms"," мс")))
                            .unwrap_or(tr("Failed","Сбой").into());
                        view.delays.insert(
                            (
                                a.parse::<usize>().unwrap_or(1) - 1,
                                b.parse::<usize>().unwrap_or(1) - 1,
                            ),
                            delay,
                        );
                        view.refresh(&ui);
                        if r.is_ok() {
                            tr("Latency measured","Задержка измерена")
                        } else {
                            tr("No response from server","Сервер не ответил")
                        }
                    }
                    "configure" if r.is_ok() => {
                        ui.set_sub_edit("".into());
                        tr("Subscription settings saved","Настройки подписки сохранены")
                    }
                    "configure" => tr("Could not save. An update may be in progress.","Не удалось сохранить. Возможно, подписка обновляется."),
                    "add" | "refresh"
                        if r.as_ref()
                            .is_err_and(|e| e.to_string() == "device limit reached") =>
                    {
                        tr("Subscription device limit reached","Достигнут лимит устройств подписки")
                    }
                    "add" | "refresh"
                        if r.as_ref().is_err_and(|e| e.to_string() == "profile busy") =>
                    {
                        tr("Subscription update in progress","Подписка уже обновляется")
                    }
                    "add" if r.is_ok() => {
                        ui.set_profile_name("".into());
                        ui.set_importing(false);
                        tr("Profile saved. Select it to view servers.","Конфиг сохранён. Выберите его для перехода к серверам.")
                    }
                    "rules" if r.is_ok() => tr("Rules saved","Правила сохранены"),
                    "rules" => tr("Could not apply rules. Check the profile and daemon version.","Не удалось применить правила. Проверьте конфиг и версию демона."),
                    "refresh" if r.is_ok() => tr("Subscription updated","Подписка обновлена"),
                    "refresh" => tr("Update failed. Check your subscription and rule destinations.","Обновление не удалось. Проверьте подписку и цели правил."),
                    "add" => tr("Check the profile name, Clash YAML or server links.","Проверьте уникальность имени, формат Clash YAML или ссылки серверов."),
                    "service" if r.is_err() => {
                        tr("Action canceled or service unavailable. Check permissions and installation files.","Действие отменено или служба недоступна. Проверьте права и файлы сборки.")
                    }
                    "service" if a == "remove" => tr("Service removed","Служба удалена"),
                    "service" => tr("Service ready. Enable TUN separately.","Служба готова. TUN включается отдельно."),
                    "tun" if r.is_err() => {
                        tr("Could not switch TUN. Check the service, profile and other proxies.","Не удалось переключить TUN. Проверьте службу, конфиг и другие прокси.")
                    }
                    "tun" if a == "off" => tr("TUN is off","TUN отключён"),
                    "tun" => tr("TUN is on","TUN включён"),
                    "boot" if r.is_err() => tr("Could not change TUN startup","Не удалось изменить запуск TUN"),
                    "boot" if a == "on" => tr("TUN will start at Windows boot","TUN будет запускаться при загрузке Windows"),
                    "boot" => tr("Early TUN startup disabled","Ранний запуск TUN отключён"),
                    "proxy" | "connect" if r.is_err() => {
                        tr("Check Windows settings and disable other proxies or PAC scripts.","Проверьте настройки Windows и отключите другой прокси или PAC.")
                    }
                    _ if r.is_err() => tr("Action failed. Check core status.","Не удалось выполнить действие. Проверьте состояние ядра."),
                    "select" => tr("Server selected","Сервер выбран"),
                    "use" => {
                        ui.set_page(1);
                        tr("Profile selected","Конфиг выбран")
                    }
                    _ => tr("Done","Готово"),
                };
                ui.set_note(message.into());
                *expiry.borrow_mut() = Instant::now() + Duration::from_secs(5);
            }
        }
        if ui.get_scanning() && !ui.get_busy() {
            if let Some((group, node)) = view.queue.pop_front() {
                ui.set_scan_progress(
                    format!("{}/{}", view.total - view.queue.len(), view.total).into(),
                );
                ui.set_busy(true);
                if let Some(row) = ui.get_nodes().iter().find(|row| row.id == node as i32 + 1) {
                    ui.set_pending(row.title);
                }
                let _ = batch_tx.send(Task::Run(
                    "ping".into(),
                    (group + 1).to_string(),
                    (node + 1).to_string(),
                ));
            } else {
                ui.set_scanning(false);
            }
        }
    });
    ui.run()?;
    Ok(())
}
