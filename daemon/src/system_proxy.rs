// SPDX-License-Identifier: GPL-3.0-only
use anyhow::{Result, ensure};
use std::{io, ptr::null};
use windows_sys::Win32::Networking::WinInet::{
    INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED, InternetSetOptionW,
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE},
    types::FromRegValue,
};

const SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
const LOCAL: &str = "127.0.0.1:17890";
const BACKUP: &str = "AstraClash_PreviousProxyServer";

fn read<T: FromRegValue>(key: &RegKey, name: &str) -> io::Result<Option<T>> {
    match key.get_value(name) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn current(key: &RegKey) -> Result<&'static str> {
    if read::<u32>(key, "ProxyEnable")?.unwrap_or(0) == 0 {
        return Ok("off");
    }
    Ok(
        if read::<String>(key, "ProxyServer")?.as_deref() == Some(LOCAL) {
            "on"
        } else {
            "other"
        },
    )
}

pub fn status() -> Result<&'static str> {
    current(&RegKey::predef(HKEY_CURRENT_USER).open_subkey(SETTINGS)?)
}

fn change(key: &RegKey, enable: bool, explicit: bool) -> Result<bool> {
    let previous = read::<String>(key, BACKUP)?;
    let server = read::<String>(key, "ProxyServer")?;
    if enable {
        ensure!(
            read::<String>(key, "AutoConfigURL")?
                .unwrap_or_default()
                .is_empty(),
            "PAC configured"
        );
        match current(key)? {
            "on" => return Ok(false),
            "other" => anyhow::bail!("another proxy is enabled"),
            _ => {}
        }
        let backup = serde_json::to_string(&server)?;
        key.set_value(BACKUP, &backup)?;
        key.set_value("ProxyServer", &LOCAL)?;
        if let Err(e) = key.set_value("ProxyEnable", &1u32) {
            change(key, false, false)?;
            return Err(e.into());
        }
        return Ok(true);
    }
    if server.as_deref() != Some(LOCAL) {
        if previous.is_some() {
            key.delete_value(BACKUP)?;
        }
        return Ok(false);
    }
    if previous.is_none() && !explicit {
        return Ok(false);
    }
    key.set_value("ProxyEnable", &0u32)?;
    if let Some(raw) = previous {
        match serde_json::from_str::<Option<String>>(&raw)? {
            Some(original) => key.set_value("ProxyServer", &original)?,
            None => key.delete_value("ProxyServer")?,
        }
        key.delete_value(BACKUP)?;
    }
    Ok(true)
}

pub fn set(enable: bool, explicit: bool) -> Result<()> {
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(SETTINGS, KEY_READ | KEY_SET_VALUE)?;
    if change(&key, enable, explicit)? {
        for option in [INTERNET_OPTION_SETTINGS_CHANGED, INTERNET_OPTION_REFRESH] {
            // SAFETY: both options accept a null session and no data.
            ensure!(
                unsafe { InternetSetOptionW(null(), option, null(), 0) } != 0,
                "WinINet refresh failed"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restores_inactive_server_and_respects_other_apps() -> Result<()> {
        let root = RegKey::predef(HKEY_CURRENT_USER);
        let path = format!(r"Software\AstraClashTest-{}", std::process::id());
        let (key, _) = root.create_subkey(&path)?;
        key.set_value("ProxyServer", &"old")?;
        change(&key, true, true)?;
        assert_eq!(current(&key)?, "on");
        change(&key, false, false)?;
        assert_eq!(current(&key)?, "off");
        assert_eq!(read::<String>(&key, "ProxyServer")?.unwrap(), "old");
        change(&key, true, true)?;
        key.set_value("ProxyServer", &"other")?;
        assert!(!change(&key, false, true)?);
        assert!(change(&key, true, true).is_err());
        assert_eq!(current(&key)?, "other");
        drop(key);
        root.delete_subkey(path)?;
        Ok(())
    }
}
