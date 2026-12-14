// SPDX-License-Identifier: GPL-3.0-only
use super::{Core, SECOND, actions, desktop, profiles, record, tun};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    ffi::c_void,
    fs, io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions},
    time::{Instant, timeout},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SECURITY_ATTRIBUTES,
    },
    System::{
        JobObjects::*, Pipes::GetNamedPipeServerProcessId, Services::*,
        Threading::GetCurrentProcess,
    },
};
const NAME: &str = "AstraClashTun";
const PIPE: &str = r"\\.\pipe\AstraClash.Tun.v1";
const LIMIT: usize = 8 * 1024 * 1024;
static STOP: tokio::sync::Notify = tokio::sync::Notify::const_new();
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Request {
    State,
    View(bool),
    Enable(String, serde_json::Value),
    Boot(bool),
    Stop,
    Restart,
    Action(Vec<String>),
}
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct State {
    pub active: bool,
    pub boot: bool,
    pub ready: bool,
    pub name: String,
}
impl Request {
    pub(crate) fn enable(name: &str, yaml: &str) -> Result<Self> {
        let data = serde_yaml::from_str(yaml).map_err(|_| anyhow::anyhow!("invalid profile"))?;
        Ok(Self::Enable(name.into(), data))
    }
}
pub(crate) fn pid() -> Option<u32> {
    // Check SCM identity before sending any profile to the privileged endpoint.
    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return None;
        }
        let svc = OpenServiceW(scm, wide(NAME).as_ptr(), SERVICE_QUERY_STATUS);
        CloseServiceHandle(scm);
        if svc.is_null() {
            return None;
        }
        let mut info: SERVICE_STATUS_PROCESS = std::mem::zeroed();
        let mut n = 0;
        let ok = QueryServiceStatusEx(
            svc,
            SC_STATUS_PROCESS_INFO,
            (&raw mut info).cast(),
            size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut n,
        );
        CloseServiceHandle(svc);
        Some(if ok != 0 && info.dwCurrentState == SERVICE_RUNNING {
            info.dwProcessId
        } else {
            0
        })
    }
}
pub(crate) async fn call(request: Request) -> Result<String> {
    timeout(12 * SECOND, async {
        let expected = pid().filter(|v| *v != 0).context("service unavailable")?;
        let mut pipe = loop {
            match ClientOptions::new().security_qos_flags(0).open(PIPE) {
                Ok(p) => break p,
                Err(e) if e.raw_os_error() == Some(231) => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                Err(e) => return Err(e.into()),
            }
        };
        let mut actual = 0;
        // SAFETY: the pipe stays open while Windows writes the PID.
        ensure!(
            unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut actual) } != 0
                && expected == actual,
            "invalid service"
        );
        let body = serde_json::to_vec(&request)?;
        ensure!(body.len() <= LIMIT, "request too large");
        pipe.write_u32(body.len() as u32).await?;
        pipe.write_all(&body).await?;
        let ok = pipe.read_u8().await?;
        let n = pipe.read_u32().await? as usize;
        ensure!(n <= LIMIT, "bad response");
        let mut data = vec![0; n];
        pipe.read_exact(&mut data).await?;
        pipe.write_u8(0).await?;
        ensure!(ok == 1, "TUN action rejected");
        Ok(String::from_utf8(data)?)
    })
    .await?
}
pub(crate) async fn state() -> Result<State> {
    if pid().is_none_or(|v| v == 0) {
        return Ok(State::default());
    }
    Ok(serde_json::from_str(&call(Request::State).await?)?)
}
fn make_pipe(sid: &str) -> Result<NamedPipeServer> {
    ensure!(
        sid.starts_with("S-1-") && sid[4..].chars().all(|c| c.is_ascii_digit() || c == '-'),
        "bad account"
    );
    let acl = wide(&format!("D:P(A;;GA;;;SY)(A;;GRGW;;;{sid})"));
    // SAFETY: Windows allocates the ACL, CreateNamedPipe copies it before LocalFree.
    unsafe {
        let mut descriptor = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let result = ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(PIPE, (&raw mut sa).cast());
        LocalFree(descriptor);
        Ok(result?)
    }
}
fn service_job() -> Result<OwnedHandle> {
    // Include the service itself so that a crash closes the sole job handle and
    // releases the virtual adapter even if the core hasn't finished starting.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let guard = OwnedHandle::from_raw_handle(job);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        ensure!(
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32
            ) != 0
                && AssignProcessToJobObject(job, GetCurrentProcess()) != 0,
            "job unavailable"
        );
        Ok(guard)
    }
}
unsafe extern "system" fn control(code: u32, _: u32, _: *mut c_void, _: *mut c_void) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => STOP.notify_one(),
        SERVICE_CONTROL_INTERROGATE => {}
        _ => return 120,
    }
    0
}
fn report(handle: SERVICE_STATUS_HANDLE, state: u32, error: u32) {
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: error,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_STOP_PENDING {
            12000
        } else {
            0
        },
    };
    unsafe {
        SetServiceStatus(handle, &status);
    }
}
unsafe extern "system" fn service_main(_: u32, _: *mut *mut u16) {
    let handle =
        unsafe { RegisterServiceCtrlHandlerExW(wide(NAME).as_ptr(), Some(control), null()) };
    if handle.is_null() {
        return;
    }
    report(handle, SERVICE_START_PENDING, 0);
    let result = (|| -> Result<()> {
        let job = service_job()?;
        // Closing our own job would terminate us before SERVICE_STOPPED.
        std::mem::forget(job);
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(run(handle))
    })();
    report(handle, SERVICE_STOPPED, if result.is_ok() { 0 } else { 1 });
}
pub fn dispatch() -> Result<()> {
    let mut name = wide(NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: null_mut(),
            lpServiceProc: None,
        },
    ];
    ensure!(
        unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } != 0,
        "start through Windows Services"
    );
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Saved {
    name: String,
    config: String,
}
struct Host {
    dir: PathBuf,
    binary: PathBuf,
    desired: Option<Saved>,
    core: Option<Core>,
    retry: Instant,
}
fn save(dir: &Path, data: Option<&Saved>) -> Result<()> {
    let dest = dir.join("boot.dpapi");
    if let Some(value) = data {
        let temp = dir.join("boot.new");
        fs::write(
            &temp,
            profiles::protect(&mut serde_json::to_vec(value)?, true)?,
        )?;
        fs::rename(temp, dest)?;
    } else if dest.try_exists()? {
        fs::remove_file(dest)?;
    }
    Ok(())
}
impl Host {
    async fn stop(&mut self) -> Result<()> {
        if let Some(c) = self.core.take() {
            c.stop().await?;
        }
        Ok(())
    }
    async fn start(&mut self, config: &str) -> Result<()> {
        let mut c = timeout(
            3 * SECOND,
            Core::spawn(&self.binary, &self.dir, config.to_owned()),
        )
        .await??;
        timeout(5 * SECOND, async {
            loop {
                ensure!(c.child.try_wait()?.is_none(), "core exited");
                if matches!(
                    timeout(Duration::from_millis(180), c.health()).await,
                    Ok(Ok(()))
                ) && adapter_ready()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        c.ready = true;
        record("Ядро TUN готово", Some(c.started.elapsed()));
        self.core = Some(c);
        Ok(())
    }
    async fn enable(&mut self, next: Saved) -> Result<()> {
        let boot = self.dir.join("boot.dpapi").try_exists()?;
        if let Some(c) = self.core.as_ref() {
            let previous = &self.desired.as_ref().context("missing state")?.config;
            if c.apply(next.config.clone()).await.is_err()
                || !adapter_ready()
                || (boot && save(&self.dir, Some(&next)).is_err())
            {
                if c.apply(previous.clone()).await.is_err() {
                    self.stop().await?;
                }
                anyhow::bail!("update failed");
            }
        } else {
            self.start(&next.config).await?;
            if boot && save(&self.dir, Some(&next)).is_err() {
                self.stop().await?;
                anyhow::bail!("cache failed");
            }
        }
        self.desired = Some(next);
        Ok(())
    }
    async fn handle(&mut self, req: Request) -> Result<String> {
        let active = self.desired.is_some();
        let boot = self.dir.join("boot.dpapi").try_exists()?;
        let name = self
            .desired
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_default();
        match req {
            Request::State => {
                return Ok(serde_json::to_string(&State {
                    active,
                    boot,
                    ready: self.core.is_some(),
                    name,
                })?);
            }
            Request::View(monitor) => {
                let mut s = desktop::Snapshot {
                    service: true,
                    tun: active,
                    boot,
                    active: name,
                    starting: active,
                    ..Default::default()
                };
                desktop::sample(&mut s, self.core.as_ref(), monitor).await?;
                return Ok(serde_json::to_string(&s)?);
            }
            Request::Enable(name, data) => {
                profiles::validate(&name)?;
                ensure!(
                    !name.eq_ignore_ascii_case(profiles::DIRECT),
                    "missing profile"
                );
                self.enable(Saved {
                    name,
                    config: tun::prepare(data)?,
                })
                .await?;
            }
            Request::Boot(enabled) => {
                if enabled {
                    ensure!(self.core.is_some(), "inactive");
                    save(&self.dir, Some(self.desired.as_ref().context("no config")?))?;
                } else {
                    save(&self.dir, None)?;
                }
            }
            Request::Stop => {
                self.stop().await?;
                self.desired = None;
                record("TUN отключён", None);
            }
            Request::Restart => {
                ensure!(active, "inactive");
                self.stop().await?;
                self.retry = Instant::now();
            }
            Request::Action(args) => {
                ensure!(
                    matches!(
                        args.first().map(String::as_str),
                        Some("mode" | "groups" | "nodes" | "select" | "ping")
                    ),
                    "unsupported action"
                );
                return actions::core_action(self.core.as_ref(), &args).await;
            }
        }
        Ok("ok".into())
    }
    async fn check(&mut self) {
        if let Some(c) = self.core.as_mut() {
            if matches!(timeout(SECOND, c.health()).await, Ok(Ok(()))) && adapter_ready() {
                c.missed = 0;
                return;
            }
            c.missed += 1;
            if c.missed < 3 {
                return;
            }
            let _ = self.stop().await;
        }
        if Instant::now() >= self.retry
            && let Some(s) = self.desired.as_ref()
        {
            let config = s.config.clone();
            if self.start(&config).await.is_err() {
                record("Ошибка запуска TUN", None);
                self.retry = Instant::now() + 5 * SECOND;
            }
        }
    }
    async fn exchange(&mut self, pipe: &mut NamedPipeServer) -> Result<()> {
        let req = timeout(SECOND, async {
            let n = pipe.read_u32().await? as usize;
            ensure!(n <= LIMIT, "request too large");
            let mut data = vec![0; n];
            pipe.read_exact(&mut data).await?;
            Ok::<_, anyhow::Error>(serde_json::from_slice::<Request>(&data)?)
        })
        .await??;
        let reply = self.handle(req).await;
        timeout(SECOND, async {
            let ok = reply.as_ref().is_ok_and(|s| s.len() <= LIMIT);
            let text = if ok {
                reply.unwrap_or_default()
            } else {
                String::new()
            };
            pipe.write_u8(u8::from(ok)).await?;
            pipe.write_u32(text.len() as u32).await?;
            pipe.write_all(text.as_bytes()).await?;
            pipe.read_u8().await?;
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }
}
fn adapter_ready() -> bool {
    use windows_sys::Win32::NetworkManagement::{
        IpHelper::ConvertInterfaceAliasToLuid, Ndis::NET_LUID_LH,
    };
    let mut luid = NET_LUID_LH::default();
    unsafe { ConvertInterfaceAliasToLuid(wide("AstraClash").as_ptr(), &mut luid) == 0 }
}

async fn run(handle: SERVICE_STATUS_HANDLE) -> Result<()> {
    let root = std::env::current_exe()?
        .parent()
        .context("no directory")?
        .to_owned();
    let dir = root.join("state");
    let mut pipe = make_pipe(fs::read_to_string(root.join("owner.sid"))?.trim())?;
    let mut host = Host {
        dir,
        binary: root.join("mihomo.exe"),
        desired: None,
        core: None,
        retry: Instant::now(),
    };
    report(handle, SERVICE_RUNNING, 0);
    record("Служба запущена", None);
    if let Ok(mut blob) = fs::read(host.dir.join("boot.dpapi")) {
        host.desired = profiles::protect(&mut blob, false)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        host.check().await;
    }
    let mut tick = tokio::time::interval(SECOND);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _=STOP.notified()=>break,
            result=pipe.connect()=>{
                result?;
                let _=host.exchange(&mut pipe).await;
                let _=pipe.disconnect();
            }
            _=tick.tick()=>host.check().await,
        }
    }
    report(handle, SERVICE_STOP_PENDING, 0);
    host.stop().await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encrypted_boot_cache_is_opt_in_and_removable() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("astra-test-boot-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let file = dir.join("boot.dpapi");
        let s = Saved {
            name: "Demo".into(),
            config: "synthetic-private-value".into(),
        };
        assert!(!file.exists());
        save(&dir, Some(&s))?;
        let mut raw = fs::read(&file)?;
        assert!(
            !raw.windows(s.config.len())
                .any(|w| w == s.config.as_bytes())
        );
        let cached: Saved = serde_json::from_slice(&profiles::protect(&mut raw, false)?)?;
        assert_eq!(cached.config, s.config);
        save(&dir, None)?;
        assert!(!file.exists());
        fs::remove_dir(&dir)?;
        Ok(())
    }
    #[tokio::test]
    async fn idle_service_never_enables_boot_or_accepts_unrelated_commands() {
        let mut host = Host {
            dir: PathBuf::from("nonexistent-test-folder"),
            binary: PathBuf::new(),
            core: None,
            desired: None,
            retry: Instant::now(),
        };
        assert!(host.handle(Request::Boot(true)).await.is_err());
        assert!(
            host.handle(Request::Action(vec!["proxy".into(), "on".into()]))
                .await
                .is_err()
        );
        assert!(host.handle(Request::Restart).await.is_err());
        let state: State =
            serde_json::from_str(&host.handle(Request::State).await.unwrap()).unwrap();
        assert!(!state.active && !state.boot && !state.ready);
    }
}
