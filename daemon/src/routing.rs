// SPDX-License-Identifier: GPL-3.0-only
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_yaml::Value;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Rule {
    pub kind: String,
    pub value: String,
    pub target: String,
    #[serde(default)]
    pub disabled: bool,
}

pub const KINDS: [&str; 6] = [
    "DOMAIN-SUFFIX",
    "DOMAIN",
    "DOMAIN-KEYWORD",
    "PROCESS-NAME",
    "PROCESS-PATH",
    "IP-CIDR",
];

pub fn destinations(config: &Value) -> Vec<String> {
    let mut list = vec![String::from("DIRECT"), String::from("REJECT")];
    for key in ["proxy-groups", "proxies"] {
        if let Some(items) = config[key].as_sequence() {
            list.extend(
                items
                    .iter()
                    .filter_map(|item| item["name"].as_str())
                    .filter(|s| !s.contains([',', '\r', '\n']))
                    .map(str::to_owned),
            );
        }
    }
    list
}

impl Rule {
    pub fn render(&self, choices: &[String]) -> Result<String> {
        ensure!(
            KINDS.contains(&self.kind.as_str()) && choices.contains(&self.target),
            "invalid rule"
        );
        let value = self.value.trim();
        ensure!(
            !value.is_empty()
                && value.len() <= 1024
                && !value.contains(',')
                && !value.chars().any(char::is_control),
            "invalid value"
        );
        if self.kind.starts_with("DOMAIN") {
            ensure!(!value.contains(['/', ':', ' ']), "enter a domain");
        }
        let mut kind = self.kind.as_str();
        if kind == "IP-CIDR" {
            let (ip, prefix) = value.split_once('/').context("missing subnet mask")?;
            let ip: std::net::IpAddr = ip.parse()?;
            if ip.is_ipv6() {
                kind = "IP-CIDR6";
            }
            ensure!(
                prefix.parse::<u8>()? <= if ip.is_ipv6() { 128 } else { 32 },
                "invalid subnet"
            );
        }
        Ok(format!("{kind},{value},{}", self.target))
    }
}

pub fn merge(source: &str, local: &[Rule]) -> Result<String> {
    if local.iter().all(|rule| rule.disabled) {
        return Ok(source.to_owned());
    }
    ensure!(local.len() <= 1000, "too many rules");
    let mut config: Value =
        serde_yaml::from_str(source).map_err(|_| anyhow::anyhow!("invalid profile"))?;
    let choices = destinations(&config);
    let mut rules = local
        .iter()
        .filter(|r| !r.disabled)
        .map(|r| r.render(&choices).map(Value::from))
        .collect::<Result<Vec<_>>>()?;
    let base = config["rules"].as_sequence_mut().context("missing rules")?;
    rules.append(base);
    *base = rules;
    serde_yaml::to_string(&config).map_err(|_| anyhow::anyhow!("serialization failed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(value: &str) -> Rule {
        Rule {
            kind: "DOMAIN-SUFFIX".into(),
            value: value.into(),
            target: "DIRECT".into(),
            disabled: false,
        }
    }
    #[test]
    fn disabled_survives_reload_and_restores_priority() {
        let old = r#"{"kind":"DOMAIN","value":"a.example","target":"DIRECT"}"#;
        let mut rules = vec![
            sample("first"),
            serde_json::from_str::<Rule>(old).unwrap(),
            sample("last"),
        ];
        let src = "rules: ['MATCH,Remote']";
        let initial = merge(src, &rules).unwrap();
        rules[1].disabled = true;
        let mut saved: Vec<Rule> =
            serde_json::from_slice(&serde_json::to_vec(&rules).unwrap()).unwrap();
        assert!(!merge(src, &saved).unwrap().contains("a.example"));
        saved[1].disabled = false;
        assert_eq!(merge(src, &saved).unwrap(), initial);
        saved[1].target = "missing".into();
        saved[1].disabled = true;
        assert_eq!(merge(src, &saved[1..2]).unwrap(), src);
    }
    #[test]
    fn personal_rules_precede_subscription() {
        let src = "rules: ['MATCH,Remote']";
        let result = merge(src, &[sample("one.example"), sample("two.example")]).unwrap();
        let data: Value = serde_yaml::from_str(&result).unwrap();
        assert_eq!(data["rules"][0], "DOMAIN-SUFFIX,one.example,DIRECT");
        assert_eq!(data["rules"][1], "DOMAIN-SUFFIX,two.example,DIRECT");
        assert_eq!(data["rules"][2], "MATCH,Remote");
        assert_eq!(merge(src, &[]).unwrap(), src);
    }
    #[test]
    fn rejects_bad_values_and_missing_targets() {
        let src = "rules: ['MATCH,DIRECT']";
        for bad in ["", "bad,REJECT", "bad\nname", "https://example.invalid"] {
            assert!(merge(src, &[sample(bad)]).is_err());
        }
        let mut r = sample("192.0.2.0/34");
        r.kind = "IP-CIDR".into();
        assert!(merge(src, &[r.clone()]).is_err());
        r.value = "2001:db8::/32".into();
        assert!(merge(src, &[r.clone()]).unwrap().contains("IP-CIDR6"));
        r.target = "missing".into();
        assert!(merge(src, &[r]).is_err());
    }
}
