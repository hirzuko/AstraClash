// SPDX-License-Identifier: GPL-3.0-only
use super::{App, Config, ModelRc, RuleItem, VecModel, View, desktop};
use daemon::routing::{KINDS, Rule};
use slint::SharedString;

use daemon::language::tr;
fn labels() -> [&'static str; 6] {
    [
        tr("Domain and subdomains", "Домен и поддомены"),
        tr("Domain", "Домен"),
        tr("Keyword", "Ключевое слово"),
        tr("Process name", "Имя процесса"),
        tr("Application path", "Путь программы"),
        tr("IP subnet", "IP-подсеть"),
    ]
}

fn label(kind: &str) -> &str {
    KINDS
        .iter()
        .position(|k| *k == kind)
        .map(|i| labels()[i])
        .unwrap_or(kind)
}
fn destination(name: &str) -> &str {
    match name {
        "DIRECT" => tr("Direct", "Напрямую"),
        "REJECT" => tr("Block", "Блокировать"),
        s => s,
    }
}
fn strings<'a>(items: impl Iterator<Item = &'a str>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(items.map(Into::into).collect::<Vec<_>>()))
}

fn summary(p: &desktop::Preview) -> String {
    let mut protocols = p.protocols.values().map(String::as_str).collect::<Vec<_>>();
    protocols.sort_unstable();
    protocols.dedup();
    format!(
        "{}: {}   ·   {}",
        tr("Servers", "Серверы"),
        p.nodes.len(),
        protocols.join(", ")
    )
}

impl View {
    pub fn configs(&self, ui: &App) {
        let s = &self.snap;
        let mut configs = Vec::new();
        for name in s
            .profiles
            .iter()
            .filter(|n| !n.eq_ignore_ascii_case("direct"))
        {
            let active = name.to_lowercase() == s.active.to_lowercase();
            let other;
            let info = if active {
                Some(&self.preview)
            } else {
                other = desktop::preview(name).ok();
                other.as_ref()
            };

            configs.push(Config {
                name: name.as_str().into(),
                active,
                interval: info.map_or(4, |p| p.options.choice()),
                hwid: info.is_some_and(|p| p.options.hwid),
                updated: info.map_or(0, |p| (p.options.updated / 60) as i32),
                due: info
                    .and_then(|p| p.options.next())
                    .map_or(0, |t| (t / 60) as i32),
                initial: name
                    .chars()
                    .next()
                    .unwrap_or('?')
                    .to_uppercase()
                    .to_string()
                    .into(),
                local: info.is_some_and(|p| p.local),
                detail: info
                    .map(summary)
                    .unwrap_or_else(|| {
                        tr("Could not read profile", "Не удалось прочитать конфиг").into()
                    })
                    .into(),
                quota: info
                    .map(|p| {
                        if p.local {
                            tr("Local list", "Локальный список")
                        } else {
                            p.quota.as_str()
                        }
                    })
                    .filter(|s| !s.is_empty())
                    .unwrap_or(tr("Subscription", "Подписка"))
                    .into(),
            });
        }
        ui.set_profiles(ModelRc::new(VecModel::from(configs)));
        ui.set_details(if s.active == "direct" {
            tr("Direct connection", "Прямое соединение").into()
        } else {
            summary(&self.preview).into()
        });
        ui.set_quota(self.preview.quota.as_str().into());

        self.load_rules(ui);
    }

    pub fn rules_name(&self) -> &str {
        self.rules_scope
            .as_ref()
            .map(|(name, _)| name.as_str())
            .unwrap_or(&self.snap.active)
    }
    fn rule_data(&self) -> &desktop::Preview {
        self.rules_scope
            .as_ref()
            .map(|(_, data)| data)
            .unwrap_or(&self.preview)
    }
    pub fn open_rules(&mut self, ui: &App, name: &str) -> anyhow::Result<()> {
        if name.is_empty() {
            self.rules_scope = None;
        } else {
            anyhow::ensure!(
                name != "direct" && self.snap.profiles.iter().any(|n| n == name),
                "unknown profile"
            );
            self.rules_scope = Some((name.into(), desktop::preview(name)?));
        }
        ui.set_edit_index(-1);
        ui.set_rule_filter("".into());
        ui.set_provider(false);
        ui.set_page(4);
        self.load_rules(ui);
        Ok(())
    }
    fn load_rules(&self, ui: &App) {
        ui.set_rule_profile(self.rules_name().into());
        ui.set_conditions(strings(labels().into_iter()));
        ui.set_destinations(strings(
            self.rule_data().targets.iter().map(|t| destination(t)),
        ));
        self.rule_rows(ui);
    }

    pub fn rule_rows(&self, ui: &App) {
        let mut rows = Vec::new();
        let filter = ui.get_rule_filter().to_lowercase();
        let mut push = |i: usize, kind: &str, value: &str, target: &str| {
            let k = label(kind);
            let dest = destination(target);
            if [value, k, dest]
                .iter()
                .any(|s| s.to_lowercase().contains(&filter))
            {
                rows.push(RuleItem {
                    kind: k.into(),
                    value: value.into(),
                    target: dest.into(),
                    id: i as i32,
                    disabled: !ui.get_provider()
                        && self.rule_data().rules.get(i).is_some_and(|r| r.disabled),
                });
            }
        };
        if ui.get_provider() {
            for (i, text) in self.rule_data().base.iter().enumerate() {
                let mut fields = text.split(',');
                let kind = fields.next().unwrap_or_default();
                if kind == "MATCH" {
                    push(
                        i,
                        kind,
                        tr("Other traffic", "Остальной трафик"),
                        fields.next().unwrap_or_default(),
                    );
                } else if KINDS.contains(&kind) {
                    push(
                        i,
                        kind,
                        fields.next().unwrap_or_default(),
                        fields.next().unwrap_or_default(),
                    );
                } else {
                    push(i, tr("Subscription", "Подписка"), text, "");
                }
            }
        } else {
            for (i, rule) in self.rule_data().rules.iter().enumerate() {
                push(i, &rule.kind, &rule.value, &rule.target);
            }
        }
        ui.set_personal_count(self.rule_data().rules.len() as i32);
        ui.set_rules(ModelRc::new(VecModel::from(rows)));
    }

    pub fn edit(&self, ui: &App, op: &str, id: i32) -> anyhow::Result<Option<Vec<Rule>>> {
        if op == "filter" {
            self.rule_rows(ui);
            return Ok(None);
        }
        let i = id as usize;
        let mut rules = self.rule_data().rules.clone();
        let choices = &self.rule_data().targets;
        ui.set_deleting(false);
        match op {
            "new" => {
                ui.set_rule_kind(0);
                ui.set_rule_dest(0);
                ui.set_rule_value("".into());
                ui.set_edit_index(-2);
                return Ok(None);
            }
            "edit" => {
                if let Some(r) = rules.get(i) {
                    ui.set_edit_index(id);
                    ui.set_rule_kind(
                        KINDS.iter().position(|s| *s == r.kind).unwrap_or_default() as i32
                    );
                    ui.set_rule_dest(
                        choices
                            .iter()
                            .position(|s| *s == r.target)
                            .map_or(-1, |i| i as i32),
                    );
                    ui.set_rule_value(r.value.as_str().into());
                }
                return Ok(None);
            }
            "toggle" if i < rules.len() => {
                rules[i].disabled = !rules[i].disabled;
                if !rules[i].disabled {
                    rules[i].render(choices)?;
                }
            }
            "save" => {
                let rule = Rule {
                    disabled: rules.get(i).is_some_and(|r| r.disabled),
                    kind: KINDS
                        .get(ui.get_rule_kind() as usize)
                        .ok_or_else(|| anyhow::anyhow!("kind"))?
                        .to_string(),
                    value: ui.get_rule_value().trim().into(),
                    target: choices
                        .get(ui.get_rule_dest() as usize)
                        .ok_or_else(|| anyhow::anyhow!("target"))?
                        .clone(),
                };
                rule.render(choices)?;
                if id == -2 {
                    rules.insert(0, rule)
                } else if let Some(r) = rules.get_mut(i) {
                    *r = rule;
                } else {
                    return Ok(None);
                }
            }
            "remove" if i < rules.len() => {
                rules.remove(i);
            }
            "up" if i > 0 && i < rules.len() => rules.swap(i, i - 1),
            "down" if i < rules.len() && i + 1 < rules.len() => rules.swap(i, i + 1),
            _ => return Ok(None),
        }
        Ok(Some(rules))
    }
}
