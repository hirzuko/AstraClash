// SPDX-License-Identifier: GPL-3.0-only
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::*};
use reqwest::Url;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

fn decode(s: &str) -> Result<String> {
    Ok(percent_encoding::percent_decode_str(s)
        .decode_utf8()?
        .into_owned())
}
fn unpack(s: &str) -> Result<String> {
    for engine in [URL_SAFE_NO_PAD, STANDARD_NO_PAD] {
        if let Ok(bytes) = engine.decode(s.trim_end_matches('=')) {
            return String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("invalid encoding"));
        }
    }
    bail!("invalid base64")
}
fn transport(node: &mut Value, net: &str, host: &str, path: &str, service: &str) -> Result<()> {
    match net {
        "" | "tcp" | "raw" => {}
        "ws" | "httpupgrade" => {
            node["network"] = json!("ws");
            let mut opts = json!({"path": if path.is_empty(){"/"}else{path}});
            if !host.is_empty() {
                opts["headers"] = json!({"Host":host});
            }
            if net == "httpupgrade" {
                opts["v2ray-http-upgrade"] = json!(true);
            }
            node["ws-opts"] = opts;
        }
        "grpc" => {
            node["network"] = json!("grpc");
            node["grpc-opts"] = json!({"grpc-service-name":service});
        }
        _ => bail!("unsupported transport"),
    }
    Ok(())
}
fn parse(line: &str) -> Result<Value> {
    if let Some(raw) = line.strip_prefix("vmess://") {
        let v: Value = serde_json::from_str(&unpack(raw)?)?;
        let get = |key: &str| v[key].as_str().unwrap_or_default();
        let port = v["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .or_else(|| get("port").parse().ok())
            .context("port")?;
        ensure!(
            port > 0 && !get("add").is_empty() && !get("id").is_empty(),
            "invalid server"
        );
        let mut node = json!({"type":"vmess","name":get("ps"),"server":get("add"),"port":port,"uuid":get("id"),"alterId":v["aid"].as_u64().or_else(||get("aid").parse().ok()).unwrap_or_default(),"cipher":if get("scy").is_empty(){"auto"}else{get("scy")},"tls":get("tls")=="tls","udp":true});
        if !get("sni").is_empty() {
            node["servername"] = json!(get("sni"));
        }
        transport(&mut node, get("net"), get("host"), get("path"), get("path"))?;
        return Ok(node);
    }
    let url = Url::parse(line).map_err(|_| anyhow::anyhow!("invalid server link"))?;
    let scheme = match url.scheme() {
        "hy2" => "hysteria2",
        s @ ("vless" | "hysteria2" | "tuic" | "trojan" | "ss") => s,
        _ => bail!("unknown protocol"),
    };
    let server = url
        .host_str()
        .context("missing server")?
        .trim_matches(['[', ']']);
    let port = url.port().filter(|p| *p > 0).context("missing port")?;
    let user = decode(url.username())?;
    ensure!(!user.is_empty(), "missing credentials");
    let q = url.query_pairs().collect::<HashMap<_, _>>();
    let get = |k: &str| q.get(k).map(|v| v.as_ref()).unwrap_or_default();
    let mut node = json!({"name":decode(url.fragment().unwrap_or_default())?,"type":scheme,"server":server,"port":port,"udp":true});
    match scheme {
        "ss" => {
            ensure!(get("plugin").is_empty(), "unsupported plugin");
            let (cipher, pass) = if let Some(password) = url.password() {
                (user, decode(password)?)
            } else {
                let decoded = unpack(&user)?;
                let (a, b) = decoded.split_once(':').context("missing password")?;
                (a.to_string(), b.to_string())
            };
            ensure!(!pass.is_empty() && !cipher.is_empty(), "invalid password");
            node["cipher"] = json!(cipher);
            node["password"] = json!(pass);
        }
        "tuic" => {
            node["uuid"] = json!(user);
            node["password"] = json!(decode(url.password().context("missing password")?)?);
            if !get("congestion_control").is_empty() {
                node["congestion-controller"] = json!(get("congestion_control"));
            }
        }
        "hysteria2" => {
            node["password"] = json!(user);
            if !get("obfs").is_empty() {
                node["obfs"] = json!(get("obfs"));
                node["obfs-password"] = json!(get("obfs-password"));
            }
        }
        "vless" | "trojan" => {
            if scheme == "vless" {
                ensure!(
                    matches!(get("security"), "" | "none" | "tls" | "reality")
                        && matches!(get("encryption"), "" | "none"),
                    "unsupported security"
                );
                node["uuid"] = json!(user);
                node["tls"] = json!(matches!(get("security"), "tls" | "reality"));
                if !get("flow").is_empty() {
                    node["flow"] = json!(get("flow"));
                }
                if get("security") == "reality" {
                    ensure!(
                        !get("pbk").is_empty() && !get("sni").is_empty(),
                        "incomplete Reality"
                    );
                    node["reality-opts"] = json!({"public-key":get("pbk"),"short-id":get("sid")});
                }
            } else {
                node["password"] = json!(user);
            }
            if !get("fp").is_empty() {
                node["client-fingerprint"] = json!(get("fp"));
            }
            transport(
                &mut node,
                get("type"),
                get("host"),
                get("path"),
                get("serviceName"),
            )?;
        }
        _ => unreachable!(),
    }
    if !get("sni").is_empty() {
        node[if scheme == "vless" {
            "servername"
        } else {
            "sni"
        }] = json!(get("sni"));
    }
    if !get("alpn").is_empty() {
        node["alpn"] = json!(get("alpn").split(',').collect::<Vec<_>>());
    }
    Ok(node)
}

pub fn convert(input: &str) -> Result<Vec<u8>> {
    let mut names = vec![];
    let mut seen: HashSet<String> = ["DIRECT", "GLOBAL", "REJECT", "Astra"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut nodes = vec![];
    for (i, line) in input.split_whitespace().enumerate() {
        ensure!(i < 1000 && line.len() < 32768, "invalid list size");
        let mut node = parse(line).map_err(|_| anyhow::anyhow!("invalid server #{}", i + 1))?;
        let base = node["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && !s.contains([',', '\r', '\n'])
                    && !s.contains("://")
                    && s.len() <= 250
            })
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Server {}", i + 1));
        let mut name = base.clone();
        let mut n = 1;
        while !seen.insert(name.clone()) {
            n += 1;
            name = format!("{base} ({n})");
        }
        node["name"] = json!(name);
        nodes.push(node);
        names.push(name);
    }
    ensure!(!nodes.is_empty(), "no servers");
    Ok(serde_json::to_vec(
        &json!({"proxies":nodes,"proxy-groups":[{"name":"Astra","type":"select","proxies":names}]}),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vless_batch_and_duplicate_names() {
        let text = "vless://test@example.org:443?security=reality&sni=example.org&pbk=example&sid=aa&fp=chrome#My%20server\nvless://test@example.org:8443?type=ws&path=%2Fws&security=tls#My%20server";
        let doc: Value = serde_json::from_slice(&convert(text).unwrap()).unwrap();
        assert_eq!(doc["proxy-groups"][0]["proxies"][1], "My server (2)");
        assert_eq!(doc["proxies"][0]["reality-opts"]["short-id"], "aa");
        assert_eq!(doc["proxies"][1]["ws-opts"]["path"], "/ws");
        assert_eq!(doc["proxies"][0]["tls"], true);
    }
    #[test]
    fn invalid_link_rejects_batch_without_echo() {
        let e = convert("trojan://test@example.org:443 vless://secret@example.org:1?type=unknown")
            .unwrap_err();
        assert_eq!(e.to_string(), "invalid server #2");
    }
    #[test]
    fn common_formats() {
        for link in [
            "trojan://a@example.org:443",
            "ss://YWVzLTI1Ni1nY206cGFzcw@example.org:443",
            "hy2://a@example.org:443",
            "tuic://a:b@example.org:443",
        ] {
            assert!(convert(link).is_ok());
        }
        let vm = STANDARD.encode(r#"{"add":"example.org","id":"demo","port":"443","net":"tcp"}"#);
        assert!(convert(&format!("vmess://{vm}")).is_ok());
    }
}
