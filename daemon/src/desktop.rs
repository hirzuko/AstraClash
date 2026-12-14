// SPDX-License-Identifier: GPL-3.0-only
use super::{Core, SECOND, actions, profiles, system_proxy};
use crate::language::{russian, tr};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio::time::timeout;

pub type Favorites = std::collections::BTreeSet<(String, String)>;

pub fn favorites() -> Result<Favorites> {
    let path = state()?.join("favorites.dpapi");
    if !path.try_exists()? {
        return Ok(Favorites::new());
    }
    let mut blob = std::fs::read(path)?;
    Ok(serde_json::from_slice(&profiles::protect(
        &mut blob, false,
    )?)?)
}

pub fn save_favorites(items: &Favorites) -> Result<()> {
    let dir = state()?;
    let temp = dir.join("favorites.new");
    std::fs::write(
        &temp,
        profiles::protect(&mut serde_json::to_vec(items)?, true)?,
    )?;
    std::fs::rename(temp, dir.join("favorites.dpapi"))?;
    Ok(())
}

pub fn dark_preference() -> bool {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme"))
        .unwrap_or(0)
        == 0
}

#[derive(Default)]
pub struct Preview {
    pub nodes: Vec<String>,
    pub protocols: std::collections::HashMap<String, String>,
    pub rules: Vec<crate::routing::Rule>,
    pub targets: Vec<String>,
    pub base: Vec<String>,
    pub quota: String,
    pub local: bool,
    pub options: crate::subscription::Options,
}

// Keep credentials and server addresses out of the model rendered by the UI.
pub fn preview(name: &str) -> Result<Preview> {
    if name.eq_ignore_ascii_case(profiles::DIRECT) {
        return Ok(Preview::default());
    }
    let (usage, rules, yaml, local, options) = profiles::details(&state()?, name)?;
    let data: serde_yaml::Value =
        serde_yaml::from_str(&yaml).map_err(|_| anyhow::anyhow!("invalid cached profile"))?;
    let mut result = node_preview(&data);
    result.rules = rules;
    result.local = local;
    result.options = options;
    result.targets = crate::routing::destinations(&data);
    result.base = data["rules"]
        .as_sequence()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .map(|s| {
            if s.contains("://") {
                tr("Hidden", "Скрыто").into()
            } else {
                s.chars().take(360).collect()
            }
        })
        .collect();
    let mut summary = vec![];
    if let Some(bytes) = usage.remaining {
        summary.push(if russian() {
            format!("Осталось {:.2} ГБ", bytes as f64 / 1073741824.0)
        } else {
            format!("{:.2} GB left", bytes as f64 / 1073741824.0)
        });
    }
    if let Some(when) = usage.expires {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        let days = when.saturating_sub(now).div_ceil(86400);
        summary.push(if days == 0 {
            tr("Expired", "Срок истёк").into()
        } else {
            if russian() {
                format!("{days} дн.")
            } else {
                format!("{days} d")
            }
        });
    }
    result.quota = summary.join("   ·   ");
    Ok(result)
}

pub async fn revise(name: &str, rules: Option<Vec<crate::routing::Rule>>) -> Result<()> {
    let dir = state()?;
    let _guard = profiles::lock(&dir, name)?;
    apply_revision(&dir, name, rules).await
}
pub(super) async fn apply_revision(
    dir: &std::path::Path,
    name: &str,
    rules: Option<Vec<crate::routing::Rule>>,
) -> Result<()> {
    let pending = profiles::stage(dir, name, rules).await?;
    let result = timeout(12 * SECOND, super::control_reply(7, Some(name))).await;
    let _ = std::fs::remove_file(pending);
    result??;
    Ok(())
}

fn node_preview(data: &serde_yaml::Value) -> Preview {
    let mut result = Preview::default();
    if let Some(nodes) = data["proxies"].as_sequence() {
        for node in nodes {
            if let (Some(name), Some(kind)) = (node["name"].as_str(), node["type"].as_str()) {
                result.nodes.push(name.to_owned());
                result
                    .protocols
                    .insert(name.to_owned(), kind.to_ascii_uppercase());
            }
        }
    }
    result
}

#[test]
fn offline_preview_preserves_order() {
    let data = serde_yaml::from_str("proxies: [{name: West, type: vless}, {name: East, type: ss}]")
        .unwrap();
    let preview = node_preview(&data);
    assert_eq!(preview.nodes, ["West", "East"]);
    assert_eq!(preview.protocols["West"], "VLESS");
}

#[derive(Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct Group {
    pub name: String,
    pub current: String,
    pub selectable: bool,
    pub nodes: Vec<String>,
}
#[derive(Default, Serialize, Deserialize, Clone)]
pub struct ProcessTraffic {
    pub name: String,
    pub count: usize,
    pub up: u64,
    pub down: u64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Connection {
    metadata: Option<Metadata>,
    upload: u64,
    download: u64,
}
#[derive(Deserialize)]
struct Metadata {
    process: Option<String>,
}

fn summarize(connections: Vec<Connection>) -> Vec<ProcessTraffic> {
    let mut items = std::collections::BTreeMap::new();
    for c in connections {
        let process = c.metadata.and_then(|m| m.process).unwrap_or_default();
        let name = process
            .rsplit(['/', '\\'])
            .next()
            .filter(|n| !n.is_empty() && !process.contains("://"))
            .unwrap_or("Без имени")
            .chars()
            .filter(|c| !c.is_control())
            .take(96)
            .collect::<String>();
        let row = items.entry(name.clone()).or_insert_with(|| ProcessTraffic {
            name,
            ..Default::default()
        });
        row.count += 1;
        row.up = row.up.saturating_add(c.upload);
        row.down = row.down.saturating_add(c.download);
    }
    let mut result = items.into_values().collect::<Vec<_>>();
    result.sort_by_key(|r| std::cmp::Reverse(r.up.saturating_add(r.down)));
    result.truncate(300);
    result
}

#[test]
fn aggregate_only_process_names() {
    let rows=summarize(serde_json::from_str(r#"[{"metadata":{"process":"C:/apps/a.exe"},"upload":5},{"metadata":{"process":"a.exe"},"download":7},{"metadata":null}]"#).unwrap());
    assert_eq!(
        (
            rows[0].name.as_str(),
            rows[0].count,
            rows[0].up,
            rows[0].down
        ),
        ("a.exe", 2, 5, 7)
    );
    assert_eq!(rows.len(), 2);
}

#[derive(Default, Serialize, Deserialize, Clone)]
pub struct Snapshot {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub service: bool,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub tun: bool,
    #[serde(default)]
    pub boot: bool,
    #[serde(default)]
    pub processes: Vec<ProcessTraffic>,
    #[serde(default)]
    pub events: Vec<String>,
    pub ready: bool,
    pub starting: bool,
    pub proxy: String,
    pub mode: String,
    pub groups: Vec<Group>,
    pub up: u64,
    pub down: u64,
    pub profiles: Vec<String>,
    pub active: String,
}
fn state() -> Result<PathBuf> {
    Ok(crate::data_root()?.join("core"))
}

pub(super) async fn snapshot(core: Option<&Core>, monitor: bool) -> Result<String> {
    let path = state()?;
    let mut s = Snapshot {
        proxy: system_proxy::status()?.into(),
        profiles: profiles::names(&path)?,
        active: profiles::active(&path)?,
        starting: core.is_some(),
        ..Default::default()
    };
    s.revision = super::REVISION.load(std::sync::atomic::Ordering::Relaxed);
    s.installed = super::service::pid().is_some();
    if super::service::pid().is_some_and(|id| id != 0) {
        let response = super::service::call(super::service::Request::View(monitor)).await?;
        let mut remote: Snapshot = serde_json::from_str(&response)?;
        if remote.tun {
            remote.installed = true;
            remote.revision = s.revision;
            remote.proxy = s.proxy;
            remote.profiles = s.profiles;
            return Ok(serde_json::to_string(&remote)?);
        }
        s.service = true;
        s.boot = remote.boot;
        if monitor {
            s.events = remote.events;
        }
    }
    sample(&mut s, core, monitor).await?;
    Ok(serde_json::to_string(&s)?)
}
pub(super) async fn sample(s: &mut Snapshot, core: Option<&Core>, monitor: bool) -> Result<()> {
    if monitor && let Ok(events) = super::EVENTS.lock() {
        s.events.extend(events.iter().cloned());
        s.events.truncate(100);
    }
    if let Some(c) = core.filter(|c| c.ready && c.missed == 0) {
        #[derive(Deserialize)]
        struct Config {
            mode: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Traffic {
            upload_total: u64,
            download_total: u64,
        }
        #[derive(Deserialize)]
        struct MonitorTraffic {
            #[serde(flatten)]
            totals: Traffic,
            connections: Option<Vec<Connection>>,
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(SECOND)
            .build()?;
        let get = |path: &str| {
            client
                .get(format!("http://{}/{path}", c.controller))
                .bearer_auth(&c.secret)
        };
        let (config, proxies, traffic) = tokio::try_join!(
            get("configs").send(),
            get("proxies").send(),
            get("connections").send()
        )?;
        s.mode = config.error_for_status()?.json::<Config>().await?.mode;
        let catalog = proxies
            .error_for_status()?
            .json::<actions::Catalog>()
            .await?;
        s.groups = catalog
            .proxies
            .into_iter()
            .filter(|(_, n)| !n.all.is_empty())
            .map(|(name, n)| Group {
                name,
                current: n.now,
                selectable: n.kind.eq_ignore_ascii_case("selector"),
                nodes: n.all,
            })
            .collect();
        let response = traffic.error_for_status()?;
        let data = if monitor {
            let info = response.json::<MonitorTraffic>().await?;
            s.processes = summarize(info.connections.unwrap_or_default());
            info.totals
        } else {
            response.json::<Traffic>().await?
        };
        s.up = data.upload_total;
        s.down = data.download_total;
        s.starting = false;
        s.ready = true;
    }
    Ok(())
}

pub async fn poll() -> Result<Snapshot> {
    poll_view(false).await
}
pub async fn poll_view(monitor: bool) -> Result<Snapshot> {
    let action = if monitor { "monitor" } else { "snapshot" };
    let reply = timeout(3 * SECOND, actions::query(&[action.into()])).await??;
    Ok(serde_json::from_str(&reply)?)
}
pub async fn command(action: &str, a: &str, b: &str) -> Result<String> {
    if action == "tun" || action == "boot" {
        return tun_control(action, a).await;
    }
    let args = match action {
        "start" | "stop" | "restart" | "use" | "shutdown" => {
            let profile = if action == "use" {
                profiles::validate(a)?;
                Some(a)
            } else {
                None
            };
            let op = super::COMMANDS
                .iter()
                .position(|v| *v == action)
                .context("invalid command")?;
            let reply = timeout(10 * SECOND, super::control_reply(op, profile)).await??;
            ensure!(!reply.contains("failed"), "command failed");
            return Ok(reply);
        }
        "mode" | "proxy" => vec![action.into(), a.into()],
        "select" | "ping" => vec![action.into(), a.into(), b.into()],
        _ => anyhow::bail!("unknown action"),
    };
    timeout(10 * SECOND, actions::query(&args)).await?
}
pub fn configure(name: &str, index: i32, hwid: bool) -> Result<()> {
    profiles::configure(
        &state()?,
        name,
        crate::subscription::Options::from_choice(index, hwid)?,
    )
}
pub async fn add(name: &str, agent: String, url: String, index: i32, hwid: bool) -> Result<()> {
    profiles::add_with(
        &state()?,
        name,
        agent,
        url,
        crate::subscription::Options::from_choice(index, hwid)?,
    )
    .await
}

pub async fn tun_control(action: &str, value: &str) -> Result<String> {
    use super::service::{self, Request};
    match (action, value) {
        ("tun", "off") => service::call(Request::Stop).await,
        ("boot", "on" | "off") => service::call(Request::Boot(value == "on")).await,
        ("tun", "on") => {
            let s = poll().await?;
            ensure!(
                s.service
                    && !s.tun
                    && s.proxy == "off"
                    && !s.active.eq_ignore_ascii_case(profiles::DIRECT),
                "check profile and proxy"
            );
            let request = Request::enable(&s.active, &profiles::load(&state()?, &s.active)?)?;
            if let Request::Enable(_, data) = &request {
                super::tun::prepare(data.clone())?;
            }
            let was_running = s.ready || s.starting;
            if was_running {
                ensure!(
                    super::control_reply(2, None).await? == "stopped",
                    "stop failed"
                );
            }
            let result = service::call(request).await;
            if result.is_err() && was_running && service::state().await.is_ok_and(|s| !s.active) {
                let _ = super::control_reply(1, None).await;
            }
            result
        }
        _ => anyhow::bail!("invalid TUN command"),
    }
}
