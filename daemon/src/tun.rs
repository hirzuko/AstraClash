// SPDX-License-Identifier: GPL-3.0-only
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::HashSet;

// Only data needed for outbound connections may cross the elevation boundary.
// No user-specified files, providers, plugins, listeners, scripts or controller.
fn check_node(node: &Value) -> Result<()> {
    let kind = node["type"].as_str().context("missing protocol")?;
    ensure!(
        matches!(
            kind,
            "ss" | "vmess" | "vless" | "trojan" | "hysteria2" | "tuic" | "http" | "socks5"
        ),
        "unsupported protocol"
    );
    ensure!(
        node["port"]
            .as_u64()
            .is_some_and(|p| (1..=65535).contains(&p)),
        "invalid port"
    );
    let server = node["server"].as_str().context("server")?;
    ensure!(
        !server.is_empty()
            && !server.contains(['/', '\\', '%'])
            && !server.chars().any(char::is_whitespace),
        "invalid server"
    );
    for (key, val) in node.as_object().context("node")? {
        match key.as_str() {
            "name"
            | "type"
            | "server"
            | "port"
            | "network"
            | "uuid"
            | "alterId"
            | "cipher"
            | "password"
            | "username"
            | "udp"
            | "tls"
            | "sni"
            | "servername"
            | "flow"
            | "client-fingerprint"
            | "packet-encoding"
            | "skip-cert-verify"
            | "encryption"
            | "obfs"
            | "obfs-password"
            | "congestion-controller"
            | "udp-relay-mode"
            | "tfo"
            | "ip-version"
            | "disable-sni"
            | "xudp"
            | "packetaddr"
            | "global-padding"
            | "authenticated-length"
            | "up"
            | "down"
            | "fast-open"
            | "reduce-rtt"
            | "dialer-proxy"
            | "mptcp" => ensure!(
                val.is_string() || val.is_boolean() || val.is_number(),
                "invalid node value"
            ),
            "alpn" => ensure!(
                val.as_array()
                    .is_some_and(|v| v.iter().all(Value::is_string)),
                "invalid alpn"
            ),
            "reality-opts" | "ws-opts" | "grpc-opts" | "http-opts" | "h2-opts" | "smux" => {
                for (field, item) in val.as_object().context("options")? {
                    ensure!(
                        matches!(
                            field.as_str(),
                            "public-key"
                                | "short-id"
                                | "support-x25519mlkem768"
                                | "path"
                                | "headers"
                                | "host"
                                | "method"
                                | "max-early-data"
                                | "early-data-header-name"
                                | "v2ray-http-upgrade"
                                | "v2ray-http-upgrade-fast-open"
                                | "grpc-service-name"
                                | "enabled"
                                | "protocol"
                                | "max-connections"
                                | "min-streams"
                                | "max-streams"
                                | "padding"
                        ),
                        "unsupported option"
                    );
                    if field == "headers" {
                        ensure!(
                            item.as_object()
                                .is_some_and(|h| h.values().all(|v| v.is_string()
                                    || v.as_array()
                                        .is_some_and(|a| a.iter().all(Value::is_string)))),
                            "invalid headers"
                        );
                    } else {
                        ensure!(
                            item.is_string()
                                || item.is_boolean()
                                || item.is_number()
                                || item
                                    .as_array()
                                    .is_some_and(|a| a.iter().all(Value::is_string)),
                            "invalid options"
                        );
                    }
                }
            }
            _ => anyhow::bail!("unsupported proxy field"),
        }
    }
    Ok(())
}

pub fn prepare(data: Value) -> Result<String> {
    let nodes = data["proxies"].as_array().context("no proxies")?;
    ensure!(!nodes.is_empty() && nodes.len() <= 4096, "invalid proxies");
    let mut names = HashSet::from(["DIRECT", "REJECT", "REJECT-DROP", "GLOBAL", "PASS"]);
    for node in nodes {
        check_node(node)?;
        let name = node["name"].as_str().context("missing name")?;
        ensure!(!name.is_empty() && names.insert(name), "duplicate proxy");
    }
    let mut groups = Vec::new();
    if let Some(items) = data["proxy-groups"].as_array() {
        for g in items {
            let name = g["name"].as_str().context("group name")?;
            ensure!(!name.is_empty() && names.insert(name), "duplicate group");
            ensure!(
                matches!(
                    g["type"].as_str(),
                    Some("select" | "fallback" | "url-test" | "load-balance")
                ),
                "unsupported group"
            );
            let list = g["proxies"].as_array().context("group list")?;
            ensure!(
                !list.is_empty() && list.iter().all(Value::is_string),
                "invalid group"
            );
            // Automatic probing is deliberately disabled during boot.
            groups.push(json!({"type":"select","name":name,"proxies":list}));
        }
    }
    for g in &groups {
        ensure!(
            g["proxies"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| names.contains(v.as_str().unwrap())),
            "unknown proxy"
        );
    }
    let rules = data["rules"].as_array().context("no rules")?;
    ensure!(!rules.is_empty(), "empty rules");
    for rule in rules {
        let text = rule.as_str().context("bad rule")?;
        let mut parts = text.split(',');
        let kind = parts.next().unwrap_or_default();
        if kind != "MATCH" {
            ensure!(
                matches!(
                    kind,
                    "DOMAIN"
                        | "DOMAIN-SUFFIX"
                        | "DOMAIN-KEYWORD"
                        | "PROCESS-NAME"
                        | "PROCESS-PATH"
                        | "IP-CIDR"
                        | "IP-CIDR6"
                        | "DST-PORT"
                        | "SRC-PORT"
                        | "NETWORK"
                        | "IP-SUFFIX"
                        | "SRC-IP-CIDR"
                        | "IN-TYPE"
                ),
                "unsupported rule"
            );
            ensure!(
                parts.next().is_some_and(|p| !p.is_empty()),
                "empty condition"
            );
        }
        ensure!(
            parts.next().is_some_and(|n| names.contains(n))
                && matches!(parts.next(), None | Some("no-resolve"))
                && parts.next().is_none(),
            "invalid rule"
        );
    }
    let config = json!({
        "mixed-port":17890,"allow-lan":false,"mode":"rule","log-level":"silent",
        "ipv6":true,"find-process-mode":"always","geo-auto-update":false,
        "profile":{"store-selected":true},
        "tun":{"enable":true,"device":"AstraClash","stack":"mixed","auto-route":true,
            "auto-detect-interface":true,"strict-route":true,"dns-hijack":["any:53","tcp://any:53"],
            "route-exclude-address":["127.0.0.0/8","10.0.0.0/8","172.16.0.0/12","192.168.0.0/16","169.254.0.0/16","::1/128","fc00::/7","fe80::/10"]},
        "dns":{"enable":true,"ipv6":true,"enhanced-mode":"fake-ip","fake-ip-range":"198.18.0.1/16",
               "fake-ip-filter":["localhost","*.local","*.lan"],"nameserver":["system"]},
        "proxies":nodes,"proxy-groups":groups,"rules":rules
    });
    serde_yaml::to_string(&config).map_err(|_| anyhow::anyhow!("invalid TUN config"))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Value {
        json!({"proxies":[{"name":"demo","type":"vless","uuid":"test","server":"example.org","port":443}],"rules":["MATCH,demo"]})
    }
    #[test]
    fn tun_owns_network_settings() {
        let mut data = sample();
        data["external-controller"] = json!("bad");
        data["allow-lan"] = json!(true);
        data["tun"] = json!({"enable":false});
        let config: Value = serde_yaml::from_str(&prepare(data).unwrap()).unwrap();
        assert_eq!(config["tun"]["enable"], true);
        assert_eq!(config["allow-lan"], false);
        assert!(config.get("external-controller").is_none());
    }
    #[test]
    fn rejects_external_sources() {
        for key in ["plugin", "certificate", "private-key", "path"] {
            let mut data = sample();
            data["proxies"][0][key] = json!("example");
            assert!(prepare(data).is_err());
        }
        let mut data = sample();
        data["rules"] = json!(["RULE-SET,external,DIRECT"]);
        assert!(prepare(data).is_err());
    }
}
