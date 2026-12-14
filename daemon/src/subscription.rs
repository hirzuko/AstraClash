// SPDX-License-Identifier: GPL-3.0-only
use anyhow::{Context, Result, ensure};
use reqwest::header::{HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

pub const HOURS: [u16; 9] = [0, 1, 3, 6, 12, 24, 48, 72, 168];
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub hours: u16,
    pub hwid: bool,
    pub updated: u64,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            hours: 12,
            hwid: false,
            updated: 0,
        }
    }
}
pub fn now() -> u64 {
    timestamp(SystemTime::now())
}
pub fn timestamp(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
impl Options {
    pub fn next(&self) -> Option<u64> {
        (self.hours != 0 && HOURS.contains(&self.hours))
            .then(|| self.updated.saturating_add(u64::from(self.hours) * 3600))
    }
    pub fn from_choice(index: i32, hwid: bool) -> Result<Self> {
        Ok(Self {
            hours: *HOURS.get(index as usize).context("invalid interval")?,
            hwid,
            updated: 0,
        })
    }
    pub fn choice(&self) -> i32 {
        HOURS.iter().position(|v| *v == self.hours).unwrap_or(4) as i32
    }
}

fn hashed_id(id: &str) -> Result<String> {
    let bytes = id.trim().as_bytes();
    ensure!(!bytes.is_empty(), "device ID unavailable");
    let mut digest = [0u8; 32];
    // SAFETY: unkeyed SHA-256, with valid input and fixed-size output buffers.
    let result = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            bytes.len().try_into()?,
            digest.as_mut_ptr(),
            32,
        )
    };
    ensure!(result >= 0, "cannot compute device ID");
    Ok(digest[..8].iter().map(|b| format!("{b:02x}")).collect())
}
fn windows_identity() -> Result<(String, String)> {
    use winreg::{
        RegKey,
        enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
    };
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let id: String = hklm
        .open_subkey_with_flags(
            r"SOFTWARE\Microsoft\Cryptography",
            KEY_READ | KEY_WOW64_64KEY,
        )?
        .get_value("MachineGuid")?;
    let build: String = hklm
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")?
        .get_value("CurrentBuildNumber")?;
    Ok((id, build))
}
fn headers(
    enabled: bool,
    identity: impl FnOnce() -> Result<(String, String)>,
) -> Result<HeaderMap> {
    let mut out = HeaderMap::new();
    if enabled {
        let (guid, build) = identity()?;
        let mut id = HeaderValue::from_str(&hashed_id(&guid)?)?;
        id.set_sensitive(true);
        out.insert("x-hwid", id);
        out.insert("x-device-os", HeaderValue::from_static("Windows"));
        out.insert("x-ver-os", HeaderValue::from_str(&format!("10.0.{build}"))?);
        out.insert("x-device-model", HeaderValue::from_static("Desktop"));
    }
    Ok(out)
}
pub fn device_headers(enabled: bool) -> Result<HeaderMap> {
    headers(enabled, windows_identity)
}
pub fn check_limit(headers: &HeaderMap) -> Result<()> {
    for (name, value) in headers {
        if ["x-hwid-limit", "x-hwid-max-devices-reached"]
            .iter()
            .any(|key| name.as_str().ends_with(key))
            && (value.as_bytes().eq_ignore_ascii_case(b"true") || value == "1")
        {
            anyhow::bail!("device limit reached");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_never_reads_identity() {
        assert!(
            headers(false, || panic!("unexpected identity read"))
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn headers_use_short_digest_only() {
        let h = headers(true, || Ok(("abc".into(), "12345".into()))).unwrap();
        assert_eq!(h["x-hwid"], "ba7816bf8f01cfea");
        assert!(h["x-hwid"].is_sensitive());
        assert_eq!(h["x-device-os"], "Windows");
        assert_eq!(h["x-ver-os"], "10.0.12345");
        assert!(!format!("{h:?}").contains("ba7816bf"));
    }
    #[test]
    fn provider_limit_is_an_error() {
        let mut h = HeaderMap::new();
        h.insert("x-hwid-limit", HeaderValue::from_static("false"));
        assert!(check_limit(&h).is_ok());
        h.insert(
            "x-hwid-max-devices-reached",
            HeaderValue::from_static("true"),
        );
        assert!(check_limit(&h).is_err());
    }
    #[test]
    fn schedule_is_per_profile() {
        let mut a = Options {
            updated: 500,
            ..Default::default()
        };
        let b = Options { hours: 1, ..a };
        assert_eq!(a.next(), Some(43700));
        assert_eq!(b.next(), Some(4100));
        a.hours = 0;
        assert_eq!(a.next(), None);
        for i in 0..HOURS.len() as i32 {
            assert_eq!(Options::from_choice(i, true).unwrap().choice(), i);
        }
        assert!(Options::from_choice(-1, false).is_err());
    }
}
