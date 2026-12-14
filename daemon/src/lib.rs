// SPDX-License-Identifier: GPL-3.0-only
mod actions;
pub mod desktop;
pub mod language;
mod links;
mod profiles;
pub mod routing;
pub mod service;
mod subscription;
mod system_proxy;
static REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
mod tun;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpStream,
        windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions},
    },
    process::{Child, Command},
    time::{Instant, timeout},
};

const PIPE: &str = r"\\.\pipe\AstraClash.daemon.v1";
const CONFIG: &str = "mixed-port: 17890\nallow-lan: false\nmode: direct\nlog-level: silent\n";
const COMMANDS: [&str; 6] = ["status", "start", "stop", "restart", "shutdown", "use"];
const SECOND: Duration = Duration::from_secs(1);

// Only static messages and durations are kept. Never store provider responses or URLs.
static EVENTS: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
fn record(message: &'static str, elapsed: Option<Duration>) {
    let Ok(mut log) = EVENTS.lock() else { return };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let extra = elapsed
        .map(|d| format!(" за {} мс", d.as_millis()))
        .unwrap_or_default();
    log.push_front(format!(
        "{:02}:{:02}:{:02} UTC     {message}{extra}",
        now / 3600 % 24,
        now / 60 % 60,
        now % 60
    ));
    log.truncate(100);
}

struct Core {
    child: Child,
    controller: std::net::SocketAddr,
    secret: String,
    started: Instant,
    ready: bool,
    missed: u8,
}

impl Core {
    async fn launch(binary: &Path, state: &Path) -> Result<Self> {
        let config = profiles::load(state, &profiles::active(state)?)?;
        Self::spawn(binary, state, config).await
    }
    async fn spawn(binary: &Path, state: &Path, config: String) -> Result<Self> {
        let started = Instant::now();
        // Avoid mistaking an existing SOCKS listener for our own.
        drop(std::net::TcpListener::bind("127.0.0.1:17890").context("mixed port 17890 in use")?);
        let controller = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("random source unavailable"))?;
        let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();

        let runtime = format!("{config}external-controller: {controller}\nsecret: '{secret}'\n");
        let mut child = Command::new(binary)
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .arg("-d")
            .arg(state)
            .args(["-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("cannot launch core")?;
        let mut input = child.stdin.take().context("missing stdin")?;
        input.write_all(runtime.as_bytes()).await?;
        drop(input);
        eprintln!("core spawned pid={}", child.id().unwrap_or_default());
        Ok(Self {
            child,
            controller,
            secret,
            started,
            ready: false,
            missed: 0,
        })
    }

    async fn apply(&self, config: String) -> Result<()> {
        let runtime = format!(
            "{config}external-controller: {}\nsecret: '{}'\n",
            self.controller, self.secret
        );
        let body = serde_json::json!({"payload": runtime}).to_string();
        let response = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(3 * SECOND)
            .build()?
            .put(format!("http://{}/configs?force=true", self.controller))
            .bearer_auth(&self.secret)
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await?;
        if !response.status().is_success() {
            bail!("core rejected profile")
        }
        timeout(SECOND, self.health()).await??;
        Ok(())
    }

    async fn switch(&self, state: &Path, name: &str) -> Result<()> {
        let candidate = profiles::load(state, name)?;
        let previous = profiles::load(state, &profiles::active(state)?)?;
        if self.apply(candidate).await.is_err() || profiles::select(state, name).is_err() {
            self.apply(previous).await?;
            bail!("switch failed");
        }
        Ok(())
    }

    async fn health(&self) -> Result<()> {
        let mut api = TcpStream::connect(self.controller).await?;
        let request = format!(
            "GET /version HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            self.controller, self.secret
        );
        api.write_all(request.as_bytes()).await?;
        let mut status = [0; 13];
        api.read_exact(&mut status).await?;
        if &status != b"HTTP/1.1 200 " {
            bail!("controller unavailable")
        }
        let mut proxy = TcpStream::connect(("127.0.0.1", 17890)).await?;
        proxy.write_all(&[5, 1, 0]).await?;
        let mut reply = [0; 2];
        proxy.read_exact(&mut reply).await?;
        if reply != [5, 0] {
            bail!("proxy unavailable")
        }
        Ok(())
    }

    async fn stop(mut self) -> Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child.kill().await?;
        }
        Ok(())
    }
}

fn backoff(failures: u32) -> Duration {
    Duration::from_millis((250_u64 << failures.min(7)).min(30_000))
}

async fn control(op: usize, profile: Option<&str>) -> Result<()> {
    println!("{}", control_reply(op, profile).await?);
    Ok(())
}

async fn control_reply(op: usize, profile: Option<&str>) -> Result<String> {
    let mut pipe = ClientOptions::new()
        .open(PIPE)
        .context("daemon unavailable")?;
    pipe.write_u8(op as u8).await?;
    if let Some(name) = profile {
        pipe.write_u8(name.len() as u8).await?;
        pipe.write_all(name.as_bytes()).await?;
    }
    let mut reply = [0; 128];
    let len = pipe.read(&mut reply).await?;
    if len == 0 {
        bail!("daemon disconnected")
    }
    let response = std::str::from_utf8(&reply[..len])?;
    pipe.write_u8(0).await?;
    if profile.is_some() && response != if op == 7 { "changed" } else { "profile active" } {
        bail!("{response}")
    }
    Ok(response.to_owned())
}

async fn receive_name(pipe: &mut NamedPipeServer) -> Result<String> {
    let size = pipe.read_u8().await? as usize;
    let mut name = vec![0; size];
    pipe.read_exact(&mut name).await?;
    let name = String::from_utf8(name)?;
    profiles::validate(&name)?;
    Ok(name)
}

async fn respond(pipe: &mut NamedPipeServer, status: &str) -> Result<()> {
    pipe.write_all(status.as_bytes()).await?;
    // Wait until the client has read the reply before disconnecting.
    pipe.read_u8().await?;
    Ok(())
}

async fn switch_idle(state: &Path, name: &str) -> Result<()> {
    let config = profiles::load(state, name)?;
    let remote = service::state().await?;
    if remote.active {
        let old = profiles::load(state, &remote.name)?;
        service::call(service::Request::enable(name, &config)?).await?;
        if profiles::select(state, name).is_err() {
            service::call(service::Request::enable(&remote.name, &old)?).await?;
            bail!("switch failed");
        }
        Ok(())
    } else {
        profiles::select(state, name)
    }
}

async fn supervise(
    binary: PathBuf,
    state: PathBuf,
    mut wanted: bool,
    mut connect: bool,
) -> Result<()> {
    let mut pipe = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(PIPE)
        .context("cannot own daemon pipe")?;
    fs::create_dir_all(&state)?;
    let mut core: Option<Core> = None;
    if wanted && service::pid().is_some() && !service::state().await.is_ok_and(|s| !s.active) {
        wanted = false;
        connect = false;
    }

    record("Демон запущен", None);
    let _scheduler = tokio::spawn(profiles::scheduler(state.clone()));
    let mut failures = 0;
    let mut next = Instant::now();
    loop {
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                result?;
                break;
            }
            connected = pipe.connect() => {
                connected?;
                let op = timeout(SECOND, pipe.read_u8()).await;
                if matches!(op, Ok(Ok(6))) {
                    let _ = timeout(9 * SECOND, actions::serve(&mut pipe, core.as_ref())).await;
                    pipe.disconnect()?;
                    continue;
                }
                let command = match op {
                    Ok(Ok(index)) => COMMANDS.get(index as usize).copied(),
                    _ => None,
                };
                if matches!(op,Ok(Ok(7))) {
                    let reply=match timeout(SECOND,receive_name(&mut pipe)).await {
                        Ok(Ok(name)) if profiles::commit(&state,&name,core.as_ref()).await.is_ok()=>"changed",
                        _=>"rejected",
                    };
                    if reply=="changed"{REVISION.fetch_add(1,std::sync::atomic::Ordering::Relaxed);}
                    record(if reply=="changed"{"Конфиг обновлён"}else{"Не удалось обновить конфиг"},None);
                    let _=timeout(SECOND,respond(&mut pipe,reply)).await;
                    pipe.disconnect()?;
                    continue;
                }
                if command == Some("use") {
                    let name = timeout(SECOND, receive_name(&mut pipe)).await;
                    let reply = match (&core, name) {
                        (None,Ok(Ok(name))) if !wanted => {
                            if switch_idle(&state,&name).await.is_ok() { "profile active" }
                            else { "invalid cached profile" }
                        }
                        (Some(active), Ok(Ok(name))) if active.ready => {
                            if active.switch(&state, &name).await.is_ok() { "profile active" }
                            else { "profile missing or rejected by core" }
                        }
                        _ => "invalid profile name or core not ready",
                    };
                    record(if reply=="profile active"{"Выбран конфиг"}else{"Ошибка переключения конфига"},None);
                    let _ = timeout(SECOND, respond(&mut pipe, reply)).await;
                    pipe.disconnect()?;
                    continue;
                }
                if matches!(command,Some("status"|"start"|"stop"|"restart"|"shutdown")) &&
                    let Ok(remote)=service::state().await && remote.active {
                    let result=match command {
                        Some("restart")=>service::call(service::Request::Restart).await.map(|_|"starting"),
                        Some("stop"|"shutdown")=>service::call(service::Request::Stop).await.map(|_|"stopped"),
                        _=>Ok(if remote.ready{"ready TUN"}else{"starting"}),
                    };
                    let stopped=result.is_ok();
                    let _=timeout(SECOND,respond(&mut pipe,result.unwrap_or("TUN failed"))).await;
                    pipe.disconnect()?;
                    if command==Some("shutdown") && stopped {break;}
                    continue;
                }
                if matches!(command, Some("stop" | "restart" | "shutdown")) {
                    record("Остановка ядра",None);
                    connect=false;
                    wanted = command == Some("restart");
                    if !wanted && system_proxy::set(false,false).is_err() {
                        let _ = timeout(SECOND, respond(&mut pipe, "proxy restore failed; check Windows settings")).await;
                        pipe.disconnect()?;
                        wanted = core.is_some();
                        continue;
                    }
                    if let Some(active) = core.take() { active.stop().await?; }
                    failures = 0;
                    next = Instant::now();
                }
                if command == Some("start") && core.is_none() {
                    wanted = true;
                    next = Instant::now();
                }
                if let Some(active) = &mut core && active.child.try_wait()?.is_some() {
                    active.ready = false;
                    next = Instant::now();
                }
                let status = match (&core, wanted, command) {
                    (_, _, None) => "invalid command".to_owned(),
                    (Some(c), _, _) if c.ready && c.missed > 0 => "unhealthy".to_owned(),
                    (Some(c), _, _) if c.ready => format!("ready pid={}", c.child.id().unwrap_or_default()),
                    (_, true, _) => "starting".to_owned(),
                    _ => "stopped".to_owned(),
                };
                let _ = timeout(SECOND, respond(&mut pipe, &status)).await;
                pipe.disconnect()?;
                if command == Some("shutdown") { break; }
            }
            _ = tokio::time::sleep_until(next), if wanted => {
                if core.is_none() {
                    match Core::launch(&binary, &state).await {
                        Ok(active) => core = Some(active),
                        Err(_) => record("Не удалось запустить ядро. Проверьте конфиг и порт",None),
                    }
                }
                if let Some(active) = &mut core
                    && active.child.try_wait()?.is_none() {
                    let probe = timeout(if active.ready { SECOND } else { Duration::from_millis(150) }, active.health()).await;
                    if matches!(probe, Ok(Ok(()))) {
                        if !active.ready {
                            record("Ядро готово",Some(active.started.elapsed()));
                            eprintln!("core ready after {} ms", active.started.elapsed().as_millis());
                        }
                        if connect {
                            connect=false;
                            if profiles::active(&state).is_ok_and(|name|!name.eq_ignore_ascii_case(profiles::DIRECT))
                                && system_proxy::set(true,false).is_err(){
                                record("Не удалось включить прокси Windows",None);
                            }
                        }
                        active.ready = true;
                        active.missed = 0;
                        if active.started.elapsed() >= 30 * SECOND { failures = 0; }
                        next = Instant::now() + SECOND;
                        continue;
                    }
                    if active.missed == 2 { eprintln!("health check failed: {probe:?}"); }
                    active.missed = active.missed.saturating_add(1);
                    if active.missed < 3 || (!active.ready && active.started.elapsed() < 5 * SECOND) {
                        next = Instant::now() + if active.ready { SECOND } else { Duration::from_millis(20) };
                        continue;
                    }
                }
                if let Some(active) = core.take() { active.stop().await?; }
                record("Ядро недоступно, повторный запуск",None);
                let delay = backoff(failures);
                eprintln!("core down, retry in {delay:?}");
                next = Instant::now() + delay;
                failures = failures.saturating_add(1);
            }
        }
    }
    system_proxy::set(false, false)?;
    if let Some(active) = core {
        active.stop().await?;
    }
    Ok(())
}

pub fn data_root() -> Result<PathBuf> {
    let exe = env::current_exe()?;
    if exe.with_file_name("portable.flag").is_file() {
        return Ok(exe.with_file_name("data"));
    }
    Ok(
        PathBuf::from(env::var_os("LOCALAPPDATA").context("missing LOCALAPPDATA")?)
            .join("AstraClash"),
    )
}

pub async fn supervise_tray(login: bool, connect: bool) -> Result<()> {
    supervise(
        env::current_exe()?.with_file_name("mihomo.exe"),
        data_root()?.join("core"),
        login,
        connect,
    )
    .await
}

#[tokio::main(flavor = "current_thread")]
pub async fn entry(cli: bool) -> Result<()> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    if cli && args.is_empty() {
        return menu().await;
    }
    if cli && args.first().is_some_and(|s| s == "run") {
        bail!("use astraclashd run")
    }
    dispatch(args).await
}

async fn menu() -> Result<()> {
    language::load();
    use language::tr;
    use std::io::{self, Write};
    println!("AstraClash   |   127.0.0.1:17890");
    loop {
        println!(
            "{}",
            tr(
                "\n1  Status           2  Start core       3  Stop core",
                "\n1  Состояние        2  Запустить ядро    3  Остановить ядро"
            )
        );
        println!(
            "{}",
            tr(
                "4  Enable Windows proxy                 5  Disable Windows proxy",
                "4  Включить прокси Windows              5  Отключить прокси Windows"
            )
        );
        println!(
            "{}",
            tr(
                "6  Select server    7  Test latency     8  Mode",
                "6  Выбрать сервер   7  Проверить пинг    8  Режим"
            )
        );
        println!(
            "{}",
            tr(
                "9  Select profile   0  Exit menu",
                "9  Выбрать профиль  0  Закрыть меню"
            )
        );
        fn prompt(text: &str) -> Result<String> {
            print!("{text} ");
            io::stdout().flush()?;
            let mut line = String::new();
            if io::stdin().read_line(&mut line)? == 0 {
                return Ok("0".into());
            }
            Ok(line.trim().to_owned())
        }
        let choice = prompt(">")?;
        let result: Result<()> = async {
            let cmd = match choice.as_str() {
                "1" => {
                    dispatch(vec!["status".into()]).await?;
                    dispatch(vec!["list".into()]).await?;
                    "info".to_owned()
                }
                "2" => "start".into(),
                "3" => "stop".into(),
                "4" => "proxy on".into(),
                "5" => "proxy off".into(),
                "6" | "7" => {
                    dispatch(vec!["groups".into()]).await?;
                    let group = prompt(tr(
                        "Group number (0 to go back):",
                        "Номер группы (0 — назад):",
                    ))?;
                    if group == "0" {
                        return Ok(());
                    }
                    dispatch(vec!["nodes".into(), group.clone().into()]).await?;
                    let node = prompt(tr(
                        "Server number (0 to go back):",
                        "Номер сервера (0 — назад):",
                    ))?;
                    if node == "0" {
                        return Ok(());
                    }
                    let op = if choice == "6" { "select" } else { "ping" };
                    format!("{op} {group} {node}")
                }
                "8" => format!("mode {}", prompt("rule / global / direct:")?),
                "9" => {
                    dispatch(vec!["list".into()]).await?;
                    format!("use {}", prompt(tr("Profile name:", "Имя профиля:"))?)
                }
                _ => return Ok(()),
            };
            dispatch(cmd.split_whitespace().map(Into::into).collect()).await
        }
        .await;
        if choice == "0" {
            return Ok(());
        }
        if let Err(e) = result {
            eprintln!("{e}");
        }
    }
}

async fn dispatch(input: Vec<std::ffi::OsString>) -> Result<()> {
    if let [op, value] = input.as_slice()
        && (op == "tun" || op == "boot")
    {
        println!(
            "{}",
            desktop::tun_control(&op.to_string_lossy(), &value.to_string_lossy()).await?
        );
        return Ok(());
    }
    if input.first().and_then(|v| v.to_str()).is_some_and(|s| {
        matches!(
            s,
            "groups" | "nodes" | "select" | "ping" | "proxy" | "mode" | "info"
        )
    }) {
        let fields = input
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        return timeout(10 * SECOND, actions::send(&fields)).await?;
    }
    let mut args = input.into_iter();
    let arg = args.next().context(
        "usage: astraclashd run <core.exe> | status | start | stop | restart | shutdown | add NAME [UA] | list | use NAME",
    )?;
    let state = data_root()?.join("core");
    if arg == "list" {
        return profiles::list(&state);
    }
    if arg == "add" {
        use std::io::IsTerminal;
        let name = args
            .next()
            .context("expected profile name")?
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid name"))?;
        profiles::validate(&name)?;
        let agent = args
            .next()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "clash.meta".into());
        let url = if std::io::stdin().is_terminal() {
            rpassword::prompt_password("Subscription URL (hidden): ")?
        } else {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            line
        };
        return profiles::add(&state, &name, agent, url).await;
    }
    if arg == "run" {
        let binary = fs::canonicalize(args.next().context("expected core path")?)?;
        let mode = args.next();
        let connect = mode.as_deref() == Some(std::ffi::OsStr::new("--connect"));
        return supervise(
            binary,
            state,
            mode.is_none_or(|a| a != "--stopped"),
            connect,
        )
        .await;
    }
    let op = COMMANDS
        .iter()
        .position(|name| arg == *name)
        .context("unknown command")?;
    let name = if arg == "use" {
        let name = args
            .next()
            .context("expected profile name")?
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid name"))?;
        profiles::validate(&name)?;
        Some(name)
    } else {
        None
    };
    timeout(10 * SECOND, control(op, name.as_deref())).await?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restart_delay_is_bounded() {
        assert_eq!(backoff(0), Duration::from_millis(250));
        assert_eq!(backoff(1), Duration::from_millis(500));
        assert_eq!(backoff(u32::MAX), 30 * SECOND);
    }
}
