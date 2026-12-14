// SPDX-License-Identifier: GPL-3.0-only
use anyhow::{Result, ensure};
use std::{os::windows::process::CommandExt, process::Command};

// Only invoked on the settings worker. The scheduled action runs the native tray
// directly, under the interactive user's token so DPAPI and HKCU are available.
const TASK: &str = r#"
$ErrorActionPreference='Stop'
$service=New-Object -ComObject 'Schedule.Service'
$service.Connect()
$folder=$service.GetFolder('\')
$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$name='AstraClash-'+$sid
$task=$null
try { $task=$folder.GetTask($name) } catch { if ($_.Exception.HResult -ne -2147024894) { throw } }
$tag='AstraClash interactive startup v1'
if ($task -and $task.Definition.RegistrationInfo.Description -ne $tag) {throw 'unrecognized task'}
$mode=$env:ASTRA_LOGIN_MODE
if ($mode -eq 'query') {
    if (!$task -or !$task.Enabled) { '0' }
    elseif ($task.Definition.Actions.Item(1).Arguments -eq '--connect') { '2' }
    else { '1' }
    exit 0
}
if ($mode -eq '0') {
    if ($task) { $folder.DeleteTask($name,0) }
} else {
    $def=$service.NewTask(0)
    $def.RegistrationInfo.Description=$tag
    $def.Principal.UserId=$sid
    $def.Principal.LogonType=3
    $def.Principal.RunLevel=0
    $def.Settings.AllowDemandStart=$true
    $def.Settings.DisallowStartIfOnBatteries=$false
    $def.Settings.StopIfGoingOnBatteries=$false
    $def.Settings.ExecutionTimeLimit='PT0S'
    $trigger=$def.Triggers.Create(9)
    $trigger.UserId=$sid
    $action=$def.Actions.Create(0)
    $action.Path=$env:ASTRA_LOGIN_EXE
    $action.WorkingDirectory=[IO.Path]::GetDirectoryName($action.Path)
    $action.Arguments=if ($mode -eq '2') {'--connect'} else {'--login'}
    $null=$folder.RegisterTaskDefinition($name,$def,6,$sid,$null,3,$null)
}
$mode
"#;

pub fn change(mode: i32) -> Result<String> {
    ensure!((-1..=2).contains(&mode), "invalid startup mode");
    let tray = std::env::current_exe()?.with_file_name("astraclash-tray.exe");
    if mode > 0 {
        ensure!(
            tray.is_file()
                && tray.with_file_name("astraclashd.exe").is_file()
                && tray.with_file_name("mihomo.exe").is_file(),
            "incomplete install"
        );
    }
    let shell = std::path::PathBuf::from(
        std::env::var_os("SystemRoot").ok_or_else(|| anyhow::anyhow!("no system folder"))?,
    )
    .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let output = Command::new(shell)
        .args(["-NoProfile", "-NonInteractive", "-Command", TASK])
        .env(
            "ASTRA_LOGIN_MODE",
            if mode < 0 {
                "query".into()
            } else {
                mode.to_string()
            },
        )
        .env("ASTRA_LOGIN_EXE", tray)
        .creation_flags(0x08000000)
        .output()?;
    let result = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    ensure!(
        output.status.success() && matches!(result.as_str(), "0" | "1" | "2"),
        "scheduler unavailable"
    );
    Ok(result)
}

pub fn setup_service(operation: &str) -> anyhow::Result<String> {
    use crate::platform::wide;
    use std::{mem::size_of, os::windows::ffi::OsStrExt};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{GetExitCodeProcess, WaitForSingleObject},
        UI::Shell::*,
    };
    anyhow::ensure!(
        matches!(operation, "install" | "remove" | "start"),
        "invalid operation"
    );
    let path = std::env::current_exe()?.with_file_name("astraclash-service.exe");
    let exe: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let verb = wide("runas");
    let params = wide(operation);
    // Windows presents its own consent dialog. Only the setup process is elevated.
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: verb.as_ptr(),
            lpFile: exe.as_ptr(),
            lpParameters: params.as_ptr(),
            nShow: SW_HIDE,
            ..Default::default()
        };
        anyhow::ensure!(
            ShellExecuteExW(&mut info) != 0 && !info.hProcess.is_null(),
            "setup cancelled"
        );
        let mut code = 1;
        let ok = WaitForSingleObject(info.hProcess, 90000) == WAIT_OBJECT_0
            && GetExitCodeProcess(info.hProcess, &mut code) != 0
            && code == 0;
        CloseHandle(info.hProcess);
        anyhow::ensure!(ok, "setup failed");
    }
    Ok(String::new())
}
