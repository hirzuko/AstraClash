// SPDX-License-Identifier: GPL-3.0-only
use std::{
    fs,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    time::Duration,
};

use crate::subscription::{self, Options};
use anyhow::{Context, Result, ensure};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

const LIMIT: usize = 4 * 1024 * 1024;
pub const DIRECT: &str = "direct";

#[derive(Serialize, Deserialize)]
struct Profile {
    #[serde(default)]
    subscription: Options,
    url: String,
    agent: String,
    config: String,
    // Pre-merged on save so cold startup doesn't have to parse YAML.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prepared: Option<String>,
    #[serde(default)]
    usage: Usage,
    #[serde(default)]
    rules: Vec<crate::routing::Rule>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Usage {
    pub remaining: Option<u64>,
    pub expires: Option<u64>,
}

fn usage(header: &str) -> Usage {
    let number = |key: &str| {
        header
            .split(';')
            .filter_map(|s| s.split_once('='))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(key))
            .and_then(|(_, v)| v.trim().parse::<u64>().ok())
    };
    Usage {
        remaining: number("total").filter(|n| *n > 0).map(|total| {
            total
                .saturating_sub(number("upload").unwrap_or(0))
                .saturating_sub(number("download").unwrap_or(0))
        }),
        expires: number("expire").filter(|n| *n > 0),
    }
}

pub(super) fn protect(data: &mut [u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input lives through the call. DPAPI owns the output until LocalFree.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        ensure!(
            ok != 0 && !output.pbData.is_null(),
            "Windows profile protection failed"
        );
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(bytes)
    }
}

pub fn validate(name: &str) -> Result<()> {
    ensure!(
        (1..=64).contains(&name.len())
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
            && name.trim() == name,
        "invalid profile name"
    );
    Ok(())
}

fn path(state: &Path, name: &str) -> Result<PathBuf> {
    validate(name)?;
    Ok(state.join("profiles").join(format!("profile-{name}.dpapi")))
}

pub fn active(state: &Path) -> Result<String> {
    match fs::read_to_string(state.join("active")) {
        Ok(name) => {
            validate(&name)?;
            Ok(name)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DIRECT.into()),
        Err(e) => Err(e.into()),
    }
}

pub fn select(state: &Path, name: &str) -> Result<()> {
    validate(name)?;
    let temp = state.join("active.new");
    fs::write(&temp, name)?;
    fs::rename(temp, state.join("active"))?;
    Ok(())
}

pub fn load(state: &Path, name: &str) -> Result<String> {
    if name.eq_ignore_ascii_case(DIRECT) {
        return Ok(super::CONFIG.into());
    }
    let profile = read(&path(state, name)?)?;
    if let Some(yaml) = profile.prepared {
        return Ok(yaml);
    }
    if profile.rules.is_empty() {
        return Ok(profile.config);
    }
    crate::routing::merge(&profile.config, &profile.rules)
}

fn read(file: &Path) -> Result<Profile> {
    let mut raw = fs::read(file).context("profile not found")?;
    let mut profile: Profile = serde_json::from_slice(&protect(&mut raw, false)?)
        .map_err(|_| anyhow::anyhow!("invalid profile cache"))?;
    if profile.subscription.updated == 0 {
        profile.subscription.updated = subscription::timestamp(fs::metadata(file)?.modified()?);
    }
    Ok(profile)
}

pub fn details(
    state: &Path,
    name: &str,
) -> Result<(Usage, Vec<crate::routing::Rule>, String, bool, Options)> {
    let p = read(&path(state, name)?)?;
    Ok((p.usage, p.rules, p.config, p.url.is_empty(), p.subscription))
}

pub fn lock(state: &Path, name: &str) -> Result<fs::File> {
    let guard = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path(state, name)?.with_extension("lock"))?;
    guard
        .try_lock()
        .map_err(|_| anyhow::anyhow!("profile busy"))?;
    Ok(guard)
}
fn write_profile(dest: &Path, p: &Profile) -> Result<()> {
    let mut blob = serde_json::to_vec(p)?;
    let temp = dest.with_extension("writing");
    fs::write(&temp, protect(&mut blob, true)?)?;
    fs::rename(temp, dest)?;
    Ok(())
}
pub fn configure(state: &Path, name: &str, mut options: Options) -> Result<()> {
    let _guard = lock(state, name)?;
    let dest = path(state, name)?;
    let mut p = read(&dest)?;
    ensure!(!p.url.is_empty(), "local list");
    options.updated = p.subscription.updated;
    p.subscription = options;
    write_profile(&dest, &p)
}

pub async fn stage(
    state: &Path,
    name: &str,
    rules: Option<Vec<crate::routing::Rule>>,
) -> Result<PathBuf> {
    let dest = path(state, name)?;
    let mut p = read(&dest)?;
    if let Some(rules) = rules {
        p.rules = rules;
    } else {
        ensure!(!p.url.is_empty(), "local list");
        (p.config, p.usage) = download(p.url.trim(), &p.agent, p.subscription.hwid).await?;
        p.subscription.updated = subscription::now();
    }
    let merged = crate::routing::merge(&p.config, &p.rules)?;
    p.prepared = (merged != p.config).then_some(merged);
    let pending = dest.with_extension("pending");
    write_profile(&pending, &p)?;
    Ok(pending)
}

pub async fn commit(state: &Path, name: &str, core: Option<&super::Core>) -> Result<()> {
    let dest = path(state, name)?;
    let pending = dest.with_extension("pending");
    let p = read(&pending)?;
    let candidate = crate::routing::merge(&p.config, &p.rules)?;
    if candidate == load(state, name)? {
        fs::rename(&pending, &dest)?;
        return Ok(());
    }
    let active_name = active(state)?;
    let remote = if cfg!(test) {
        super::service::State::default()
    } else {
        super::service::state().await?
    };
    if remote.active && remote.name.to_lowercase() == name.to_lowercase() {
        use super::service::{Request, call};
        let previous = load(state, name)?;
        call(Request::enable(name, &candidate)?).await?;
        if fs::rename(&pending, &dest).is_err() {
            call(Request::enable(name, &previous)?).await?;
            anyhow::bail!("profile save failed");
        }
    } else if let Some(c) = core.filter(|_| active_name.to_lowercase() == name.to_lowercase()) {
        ensure!(c.ready, "core not ready");
        let previous = load(state, name)?;
        if c.apply(candidate).await.is_err() || fs::rename(&pending, &dest).is_err() {
            c.apply(previous).await?;
            anyhow::bail!("update rejected");
        }
    } else {
        fs::rename(&pending, &dest)?;
    }
    Ok(())
}

pub fn names(state: &Path) -> Result<Vec<String>> {
    let mut names = vec![DIRECT.to_owned()];
    let dir = state.join("profiles");
    if dir.try_exists()? {
        for entry in fs::read_dir(dir)? {
            let file = entry?.file_name();
            if let Some(name) = file
                .to_str()
                .and_then(|s| s.strip_prefix("profile-"))
                .and_then(|s| s.strip_suffix(".dpapi"))
                && validate(name).is_ok()
            {
                names.push(name.to_owned());
            }
        }
    }
    names.sort();
    Ok(names)
}

pub fn list(state: &Path) -> Result<()> {
    let names = names(state)?;
    let current = active(state)?;
    for name in names {
        let mark = if current.to_lowercase() == name.to_lowercase() {
            "*"
        } else {
            " "
        };
        println!("{mark} {name}");
    }
    Ok(())
}

fn compile(bytes: &[u8]) -> Result<String> {
    let mut source: Value = serde_yaml::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("expected a Clash YAML subscription"))?;
    let map = source
        .as_mapping_mut()
        .context("expected a Clash YAML mapping")?;
    ensure!(
        !map.contains_key("proxy-providers") && !map.contains_key("rule-providers"),
        "external providers are not supported yet"
    );
    let nodes = map
        .get("proxies")
        .and_then(Value::as_sequence)
        .context("missing proxies")?;
    ensure!(
        !nodes.is_empty()
            && nodes
                .iter()
                .all(|n| n["name"].is_string() && n["type"].is_string()),
        "invalid proxy list"
    );
    let first = nodes[0]["name"].as_str().unwrap().to_owned();
    // The subscription cannot supply listeners, controller settings or hooks.
    let mut config: Value = serde_yaml::from_str(super::CONFIG)?;
    config["mode"] = Value::from("rule");
    for key in ["proxies", "proxy-groups", "rules"] {
        if let Some(items) = map.remove(key) {
            ensure!(items.is_sequence(), "expected a YAML list");
            config[key] = items;
        }
    }
    if let Some(rules) = config["rules"].as_sequence() {
        for rule in rules {
            let text = rule.as_str().context("invalid rule")?.to_ascii_uppercase();
            ensure!(
                !["GEOIP,", "GEOSITE,", "IP-ASN,", "RULE-SET,"]
                    .iter()
                    .any(|key| text.contains(key)),
                "this subscription requires external rule data"
            );
        }
    }
    if config["rules"].as_sequence().is_none_or(Vec::is_empty) {
        let target = config["proxy-groups"]
            .as_sequence()
            .and_then(|g| g.first())
            .and_then(|g| g["name"].as_str())
            .unwrap_or(&first);
        config["rules"] = Value::Sequence(vec![Value::from(format!("MATCH,{target}"))]);
    }
    serde_yaml::to_string(&config).map_err(|_| anyhow::anyhow!("cannot serialize profile"))
}

async fn download(url: &str, agent: &str, hwid: bool) -> Result<(String, Usage)> {
    let url = Url::parse(url).map_err(|_| anyhow::anyhow!("invalid URL"))?;
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && url.host_str() == Some("127.0.0.1")),
        "use HTTPS for subscriptions"
    );
    ensure!(!hwid || url.scheme() == "https", "HWID requires HTTPS");
    let headers = subscription::device_headers(hwid)?;
    let client = Client::builder()
        .no_proxy()
        .user_agent(agent)
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| anyhow::anyhow!("invalid User-Agent or TLS configuration"))?;
    let mut response = client
        .get(url)
        .headers(headers)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("subscription download failed"))?;
    subscription::check_limit(response.headers())?;
    ensure!(
        response.status().is_success(),
        "subscription HTTP status {}",
        response.status().as_u16()
    );
    let info = usage(
        response
            .headers()
            .get("subscription-userinfo")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("incomplete subscription"))?
    {
        ensure!(
            bytes.len() + chunk.len() <= LIMIT,
            "subscription exceeds 4 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok((compile(&bytes)?, info))
}

pub async fn add(state: &Path, name: &str, agent: String, url: String) -> Result<()> {
    add_with(state, name, agent, url, Options::default()).await
}
pub async fn add_with(
    state: &Path,
    name: &str,
    agent: String,
    url: String,
    mut options: Options,
) -> Result<()> {
    ensure!(!name.eq_ignore_ascii_case(DIRECT), "direct is reserved");
    let dest = path(state, name)?;
    ensure!(!dest.try_exists()?, "profile already exists");
    ensure!(url.len() <= LIMIT, "input too large");
    let (config, usage, url) =
        if url.trim_start().starts_with("https://") || url.starts_with("http://") {
            let (config, usage) = download(url.trim(), &agent, options.hwid).await?;
            (config, usage, url)
        } else {
            (
                compile(&crate::links::convert(&url)?)?,
                Usage::default(),
                String::new(),
            )
        };
    if url.is_empty() {
        options.hours = 0;
        options.hwid = false;
    }
    options.updated = subscription::now();
    let mut json = serde_json::to_vec(&Profile {
        subscription: options,
        url,
        agent,
        config,
        usage,
        rules: vec![],
        prepared: None,
    })?;
    let bytes = protect(&mut json, true)?;
    fs::create_dir_all(state.join("profiles"))?;
    let mut file = fs::File::create_new(dest)?;
    std::io::Write::write_all(&mut file, &bytes)?;
    file.sync_all()?;
    println!("saved {name}");
    Ok(())
}

#[derive(Clone, Copy)]
struct Deadline {
    stamp: std::time::SystemTime,
    due: Option<u64>,
}
fn deadline(dest: &Path, old: Option<Deadline>) -> Result<Deadline> {
    let stamp = fs::metadata(dest)?.modified()?;
    if let Some(e) = old.filter(|e| e.stamp == stamp) {
        return Ok(e);
    }
    let p = read(dest)?;
    Ok(Deadline {
        stamp,
        due: if p.url.is_empty() {
            None
        } else {
            p.subscription.next()
        },
    })
}

pub async fn scheduler(state: PathBuf) {
    use std::collections::HashMap;
    let mut entries: HashMap<String, Deadline> = HashMap::new();
    loop {
        // Startup uses only the cache. Missed intervals coalesce on the next sweep.
        tokio::time::sleep(Duration::from_secs(60)).await;
        let Ok(names) = names(&state) else { continue };
        entries.retain(|name, _| names.contains(name));
        for name in names
            .into_iter()
            .filter(|n| !n.eq_ignore_ascii_case(DIRECT))
        {
            let Ok(file) = path(&state, &name) else {
                continue;
            };
            let Ok(mut entry) = deadline(&file, entries.get(&name).copied()) else {
                continue;
            };
            if entry.due.is_some_and(|t| t <= subscription::now()) {
                let Ok(_guard) = lock(&state, &name) else {
                    continue;
                };
                if fs::metadata(&file).and_then(|v| v.modified()).ok() != Some(entry.stamp) {
                    continue;
                }
                match super::desktop::apply_revision(&state, &name, None).await {
                    Ok(()) => {
                        entries.remove(&name);
                        super::record("Подписка обновлена по расписанию", None);
                        continue;
                    }
                    Err(e) => {
                        let limit = e.to_string() == "device limit reached";
                        entry.due =
                            Some(subscription::now() + if limit { 12 * 3600 } else { 15 * 60 });
                        super::record(
                            if limit {
                                "Лимит устройств подписки"
                            } else {
                                "Не удалось обновить подписку. Повтор через 15 минут"
                            },
                            None,
                        );
                    }
                }
            }
            entries.insert(name, entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_profiles_migrate_and_keep_independent_schedules() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("astra-schedule-{}", std::process::id()));
        fs::create_dir(&dir)?;
        fs::create_dir(dir.join("profiles"))?;
        for name in ["Alpha", "Beta"] {
            let file = path(&dir, name)?;
            let mut legacy = serde_json::to_vec(&serde_json::json!({
                "url":"https://example.invalid/test","config":"rules: ['MATCH,DIRECT']","agent":"Example/1",
                "rules":[{"kind":"DOMAIN","target":"DIRECT","value":"demo.example","disabled":true}]
            }))?;
            fs::write(&file, protect(&mut legacy, true)?)?;
            let old = read(&file)?;
            assert_eq!(old.subscription.hours, 12);
            assert!(!old.subscription.hwid);
            assert_eq!(
                deadline(&file, None)?.due,
                Some(old.subscription.updated + 43200)
            );
        }
        let before = read(&path(&dir, "Alpha")?)?;
        let guard = lock(&dir, "Alpha")?;
        assert!(configure(&dir, "Alpha", Options::default()).is_err());
        drop(guard);
        configure(&dir, "Alpha", Options::from_choice(0, true)?)?;
        let a = read(&path(&dir, "Alpha")?)?;
        assert_eq!(a.subscription.updated, before.subscription.updated);
        assert!(a.subscription.hwid && a.subscription.next().is_none());
        assert_eq!(a.rules, before.rules);
        assert_eq!(a.agent, "Example/1");
        assert_eq!(a.config, before.config);
        let b = read(&path(&dir, "Beta")?)?;
        assert!(!b.subscription.hwid);
        assert_eq!(b.subscription.hours, 12);
        fs::remove_file(path(&dir, "Alpha")?.with_extension("lock"))?;
        for name in ["Alpha", "Beta"] {
            fs::remove_file(path(&dir, name)?)?;
        }
        fs::remove_dir(dir.join("profiles"))?;
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn encrypted_local_lists_keep_independent_rule_state() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("astra-local-{}", std::process::id()));
        fs::create_dir(&dir)?;
        for name in ["Alpha", "Beta"] {
            add(
                &dir,
                name,
                String::new(),
                "vless://demo@example.org:443?security=tls#Test".into(),
            )
            .await?;
            assert!(details(&dir, name)?.1.is_empty());
            assert!(deadline(&path(&dir, name)?, None)?.due.is_none());
            assert!(load(&dir, name)?.contains("MATCH,Astra"));
        }
        let mut rule = crate::routing::Rule {
            kind: "DOMAIN".into(),
            value: "example.net".into(),
            target: "DIRECT".into(),
            disabled: false,
        };
        for disabled in [false, true, false] {
            rule.disabled = disabled;
            stage(&dir, "Alpha", Some(vec![rule.clone()])).await?;
            commit(&dir, "Alpha", None).await?;
            assert_eq!(details(&dir, "Alpha")?.1, vec![rule.clone()]);
            assert_eq!(
                load(&dir, "Alpha")?.contains("DOMAIN,example.net,DIRECT"),
                !disabled
            );
            assert!(!load(&dir, "Beta")?.contains("example.net"));
        }
        for name in ["Alpha", "Beta"] {
            fs::remove_file(path(&dir, name)?)?;
        }
        fs::remove_dir(dir.join("profiles"))?;
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn subscription_metadata() {
        let u = usage("Upload=7; download=40; total=100; expire=9876");
        assert_eq!(u.remaining, Some(53));
        assert_eq!(u.expires, Some(9876));
        assert_eq!(usage("total=10;download=11").remaining, Some(0));
        assert_eq!(usage("expire=0").expires, None);
    }
    #[tokio::test]
    async fn local_subscription_uses_custom_agent_and_encrypted_cache() -> Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/fixture", server.local_addr()?);
        let task = tokio::spawn(async move {
            let (mut socket, _) = server.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut agent_ok = false;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                if line.trim().is_empty() {
                    break;
                }
                agent_ok |= line.trim().eq_ignore_ascii_case("User-Agent: TestAgent/1");
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nproxies: [{name: demo, type: direct}]\n").await.unwrap();
            agent_ok
        });
        let state = std::env::temp_dir().join(format!("astra-test-{}", std::process::id()));
        fs::create_dir(&state)?;
        add(&state, "one", "TestAgent/1".into(), url.clone()).await?;
        assert!(task.await?);
        let file = path(&state, "one")?;
        let raw = fs::read(&file)?;
        assert!(!raw.windows(url.len()).any(|s| s == url.as_bytes()));
        assert!(load(&state, "one")?.contains("MATCH,demo"));
        fs::remove_file(file)?;
        fs::remove_dir(state.join("profiles"))?;
        fs::remove_dir(state)?;
        Ok(())
    }
    #[test]
    fn restrict_names() {
        for name in ["", "../other", "x:y", "a\\b", "https://example.invalid"] {
            assert!(validate(name).is_err());
        }
        validate("Дом-2").unwrap();
    }
    #[test]
    fn strips_control_fields_and_supplies_route() {
        let config = compile(b"proxies: [{name: demo, type: direct}]\nexternal-controller: bad\nallow-lan: true\nsecret: test\n").unwrap();
        assert!(!config.contains("secret") && !config.contains("controller"));
        assert!(config.contains("allow-lan: false") && config.contains("MATCH,demo"));
    }
    #[test]
    fn invalid_input_fails_without_echo() {
        for input in ["token", "proxies: [token", "proxies: []"] {
            assert!(
                !compile(input.as_bytes())
                    .unwrap_err()
                    .to_string()
                    .contains("token")
            );
        }
    }
}
