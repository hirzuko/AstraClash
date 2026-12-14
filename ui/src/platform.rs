// SPDX-License-Identifier: GPL-3.0-only
use std::{os::windows::process::CommandExt, process::Command, ptr::null};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
    System::Threading::{CREATE_NO_WINDOW, CreateMutexW},
    UI::WindowsAndMessaging::*,
};

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
pub fn unique(name: &str) -> bool {
    // Keep the handle until process exit.
    unsafe {
        !CreateMutexW(null(), 0, wide(name).as_ptr()).is_null()
            && GetLastError() != ERROR_ALREADY_EXISTS
    }
}
pub fn focus() -> bool {
    unsafe {
        let w = FindWindowW(null(), wide("AstraClash").as_ptr());
        if w.is_null() {
            return false;
        }
        if IsIconic(w) != 0 {
            ShowWindow(w, SW_RESTORE);
        }
        SetForegroundWindow(w);
        true
    }
}
pub fn spawn(exe: &str, args: &[&str]) -> anyhow::Result<()> {
    let dir = std::env::current_exe()?.parent().unwrap().to_owned();
    Command::new(dir.join(exe))
        .current_dir(dir)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}

pub async fn connect_proxy() -> anyhow::Result<String> {
    use daemon::desktop;
    use std::time::{Duration, Instant};
    let before = desktop::poll().await?;
    anyhow::ensure!(before.proxy == "off", "another proxy is enabled");
    if !before.ready && !before.starting {
        desktop::command("start", "", "").await?;
    }
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let current = desktop::poll().await?;
        anyhow::ensure!(
            current.active == before.active && current.proxy == "off",
            "state changed"
        );
        if current.ready {
            return desktop::command("proxy", "on", "").await;
        }
        anyhow::ensure!(Instant::now() < deadline, "startup timed out");
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}
