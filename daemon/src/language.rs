// SPDX-License-Identifier: GPL-3.0-only
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};

static RU: AtomicBool = AtomicBool::new(false);
pub fn russian() -> bool {
    RU.load(Ordering::Relaxed)
}
pub fn tr<'a>(en: &'a str, ru: &'a str) -> &'a str {
    if russian() { ru } else { en }
}

fn is_ru(s: &str) -> bool {
    s.trim() == "ru"
}
pub fn load() {
    let ru = crate::data_root()
        .ok()
        .and_then(|dir| std::fs::read_to_string(dir.join("language")).ok())
        .is_some_and(|s| is_ru(&s));
    RU.store(ru, Ordering::Relaxed);
}
pub fn save(ru: bool) -> Result<()> {
    let dir = crate::data_root()?;
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("language"), if ru { "ru" } else { "en" })?;
    RU.store(ru, Ordering::Relaxed);
    Ok(())
}

// The daemon and an already-installed service may still emit Russian event text.
pub fn event(line: &str) -> String {
    if russian() {
        return line.to_owned();
    }
    let Some((timestamp, message)) = line.split_once(" UTC     ") else {
        return line.to_owned();
    };
    let (body, elapsed) = message.split_once(" за ").unwrap_or((message, ""));
    let label = match body {
        "Демон запущен" => "Daemon started",
        "Конфиг обновлён" => "Profile updated",
        "Не удалось обновить конфиг" => "Profile update failed",
        "Выбран конфиг" => "Profile selected",
        "Ошибка переключения конфига" => "Could not switch profiles",
        "Остановка ядра" => "Stopping core",
        "Не удалось запустить ядро. Проверьте конфиг и порт" => {
            "Could not start core. Check the profile and port"
        }
        "Ядро готово" => "Core ready",
        "Не удалось включить прокси Windows" => {
            "Could not enable Windows proxy"
        }
        "Ядро недоступно, повторный запуск" => {
            "Core unavailable, restarting"
        }
        "Подписка обновлена по расписанию" => {
            "Scheduled subscription update complete"
        }
        "Лимит устройств подписки" => "Subscription device limit reached",
        "Не удалось обновить подписку. Повтор через 15 минут" => {
            "Subscription update failed. Retrying in 15 minutes"
        }
        "Ядро TUN готово" => "TUN core ready",
        "Ошибка запуска TUN" => "TUN startup failed",
        "Служба запущена" => "Service started",
        "TUN отключён" => "TUN is off",
        _ => return line.to_owned(),
    };
    let suffix = if elapsed.is_empty() {
        String::new()
    } else {
        format!(" in {}", elapsed.replace(" мс", " ms"))
    };
    format!("{timestamp} UTC     {label}{suffix}")
}
#[cfg(test)]
mod tests {
    #[test]
    fn english_unless_russian_selected() {
        assert!(!super::is_ru(""));
        assert!(!super::is_ru("en"));
        assert!(!super::is_ru("unknown"));
        assert!(super::is_ru("ru\n"));
    }
    #[test]
    fn translates_timed_events_only() {
        assert_eq!(
            super::event("10:10:01 UTC     Ядро готово за 53 мс"),
            "10:10:01 UTC     Core ready in 53 ms"
        );
        assert_eq!(super::event("personal name"), "personal name");
    }
}
