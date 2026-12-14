// SPDX-License-Identifier: GPL-3.0-only
use super::{Core, PIPE, SECOND, system_proxy};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Method, Url};
use serde::Deserialize;
use std::collections::BTreeMap;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer},
    time::timeout,
};

#[derive(Deserialize)]
pub(super) struct Catalog {
    pub(super) proxies: BTreeMap<String, Node>,
}
#[derive(Deserialize)]
pub(super) struct Node {
    #[serde(default)]
    pub(super) all: Vec<String>,
    #[serde(default)]
    pub(super) now: String,
    #[serde(rename = "type")]
    pub(super) kind: String,
}

fn index(text: &str) -> Result<usize> {
    text.parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .context("invalid number")
}

fn label(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(160).collect()
}

fn endpoint(core: &Core, path: &[&str]) -> Result<Url> {
    let mut url = Url::parse(&format!("http://{}/", core.controller))?;
    for part in path {
        ensure!(!matches!(*part, "." | ".." | ""), "invalid name");
        url.path_segments_mut().unwrap().push(part);
    }
    Ok(url)
}

async fn execute(core: Option<&Core>, args: &[String]) -> Result<String> {
    let fields = args.iter().map(String::as_str).collect::<Vec<_>>();
    let fields = fields.as_slice();
    match fields {
        ["snapshot"] => return super::desktop::snapshot(core, false).await,
        ["monitor"] => return super::desktop::snapshot(core, true).await,
        ["proxy", "off"] => {
            system_proxy::set(false, true)?;
            return Ok(format!("Windows proxy: {}", system_proxy::status()?));
        }
        ["info"] if core.is_none() => {
            return Ok(format!("Windows proxy: {}", system_proxy::status()?));
        }
        ["proxy"] => return Ok(format!("Windows proxy: {}", system_proxy::status()?)),
        _ => {}
    }
    if super::service::state().await?.active {
        ensure!(fields.first() != Some(&"proxy"), "TUN is active");
        return super::service::call(super::service::Request::Action(args.to_vec())).await;
    }
    core_action(core, args).await
}

pub(super) async fn core_action(core: Option<&Core>, args: &[String]) -> Result<String> {
    let fields = args.iter().map(String::as_str).collect::<Vec<_>>();
    let fields = fields.as_slice();
    let core = core
        .filter(|c| c.ready && c.missed == 0)
        .context("core not ready")?;
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(6 * SECOND)
        .build()?;
    let request = |method, url| client.request(method, url).bearer_auth(&core.secret);
    match fields {
        ["proxy", "on"] => {
            timeout(SECOND, core.health()).await??;
            system_proxy::set(true, true)?;
            return Ok("Windows proxy: on".into());
        }
        ["mode"] | ["info"] => {
            #[derive(Deserialize)]
            struct Settings {
                mode: String,
            }
            let settings = request(Method::GET, endpoint(core, &["configs"])?)
                .send()
                .await?
                .error_for_status()?
                .json::<Settings>()
                .await?;
            return Ok(format!(
                "Mode: {} | Windows proxy: {} | 127.0.0.1:17890",
                label(&settings.mode),
                system_proxy::status()?
            ));
        }
        ["mode", mode @ ("rule" | "global" | "direct")] => {
            request(Method::PATCH, endpoint(core, &["configs"])?)
                .json(&serde_json::json!({"mode":mode}))
                .send()
                .await?
                .error_for_status()?;
            return Ok(format!("Mode: {mode}"));
        }
        ["groups"] | ["nodes", _] | ["select" | "ping", _, _] => {}
        _ => bail!("invalid command"),
    }
    let catalog = request(Method::GET, endpoint(core, &["proxies"])?)
        .send()
        .await?
        .error_for_status()?
        .json::<Catalog>()
        .await?;
    let groups = catalog
        .proxies
        .iter()
        .filter(|(_, g)| !g.all.is_empty())
        .collect::<Vec<_>>();
    if fields == ["groups"] {
        return Ok(groups
            .iter()
            .enumerate()
            .map(|(i, (name, g))| {
                format!(
                    "{}. {} [{}] -> {}",
                    i + 1,
                    label(name),
                    label(&g.kind),
                    label(&g.now)
                )
            })
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let (name, group) = *groups.get(index(fields[1])?).context("unknown group")?;
    if fields[0] == "nodes" {
        return Ok(group
            .all
            .iter()
            .enumerate()
            .map(|(i, n)| {
                format!(
                    "{} {}. {}",
                    if n == &group.now { "*" } else { " " },
                    i + 1,
                    label(n)
                )
            })
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let node = group.all.get(index(fields[2])?).context("unknown node")?;
    if fields[0] == "select" {
        ensure!(
            group.kind.eq_ignore_ascii_case("selector"),
            "automatic group"
        );
        request(Method::PUT, endpoint(core, &["proxies", name])?)
            .json(&serde_json::json!({"name":node}))
            .send()
            .await?
            .error_for_status()?;
        Ok(format!("{} -> {}", label(name), label(node)))
    } else {
        #[derive(Deserialize)]
        struct Delay {
            delay: u64,
        }
        let delay = request(Method::GET, endpoint(core, &["proxies", node, "delay"])?)
            .query(&[
                ("url", "https://www.gstatic.com/generate_204"),
                ("timeout", "4000"),
            ])
            .send()
            .await?
            .error_for_status()?
            .json::<Delay>()
            .await?;
        ensure!(delay.delay > 0, "timeout");
        Ok(format!("{}: {} ms", label(node), delay.delay))
    }
}

async fn receive(pipe: &mut NamedPipeServer) -> Result<Vec<String>> {
    let len = pipe.read_u16().await? as usize;
    ensure!(len <= 512, "oversize");
    let mut data = vec![0; len];
    pipe.read_exact(&mut data).await?;
    Ok(serde_json::from_slice(&data)?)
}

pub async fn serve(pipe: &mut NamedPipeServer, core: Option<&Core>) -> Result<()> {
    let args = timeout(SECOND, receive(pipe)).await??;
    let (ok, text) = match execute(core, &args).await {
        Ok(s) if s.len() <= 2_000_000 => (1, s),
        _ => (
            0,
            match args.first().map(String::as_str) {
                Some("proxy") => {
                    "Cannot change proxy. Check the core, other proxies and PAC settings."
                }
                Some("ping") => "Delay test failed or timed out.",
                Some("select") => "Choose a Selector group and a valid node number.",
                _ => "Check command, group number and core status.",
            }
            .to_owned(),
        ),
    };
    pipe.write_u8(ok).await?;
    pipe.write_u32(text.len() as u32).await?;
    super::respond(pipe, &text).await
}

pub async fn send(args: &[String]) -> Result<()> {
    println!("{}", query(args).await?);
    Ok(())
}

pub(super) async fn query(args: &[String]) -> Result<String> {
    let bytes = serde_json::to_vec(args)?;
    ensure!(bytes.len() <= 512, "command too long");
    let mut pipe = ClientOptions::new().open(PIPE)?;
    pipe.write_u8(6).await?;
    pipe.write_u16(bytes.len() as u16).await?;
    pipe.write_all(&bytes).await?;
    let ok = pipe.read_u8().await?;
    let len = pipe.read_u32().await? as usize;
    ensure!(len <= 2_000_000, "oversize reply");
    let mut data = vec![0; len];
    pipe.read_exact(&mut data).await?;
    pipe.write_u8(0).await?;
    let text = String::from_utf8(data)?;
    ensure!(ok == 1, "{text}");
    Ok(text)
}
